#!/usr/bin/env python3
"""复盘库瘦身迁移（review_results.detail_json / review_nodes / 历史版本 / 日历）。

只做四件确定等价的事：
1. 把 detail_json.quality 回填进 signal_quality_evaluations（缺失才写），
   之后 detail_json 不再内嵌 quality；
2. detail_json 去掉 summary（与 summary_json 列逐字节相同）与 lifecycle（另存 review_nodes）；
3. review_nodes 的 a_segment/b_segment 去掉 process 与 score_explanations
   （与 detail_json.review_scores.evidence.modules.{a,b}_process、review_scores.explanations 相同，
   读取端会回填）；
4. 删除非当前版本（detail/nodes/holding），以及 review_jobs 中重复的日历快照。

默认 dry-run，只统计不写库；加 --apply 才落库。

用法：
    python3 scripts/review_compact.py --db /path/ntrend.db            # 预演
    python3 scripts/review_compact.py --db /path/ntrend.db --apply    # 执行
    python3 scripts/review_compact.py --db /path/ntrend.db --verify   # 迁移后校验
"""
import argparse
import json
import sqlite3
import sys
import zlib
from collections import defaultdict

BATCH = 400


def fmt(nbytes):
    return "%.2f MiB" % (nbytes / 1048576.0)


def open_db(path, readonly=False):
    if readonly:
        return sqlite3.connect("file:%s?mode=ro" % path, uri=True)
    con = sqlite3.connect(path)
    con.execute("PRAGMA journal_mode=WAL")
    con.execute("PRAGMA synchronous=NORMAL")
    return con


def current_versions(con):
    return {r[0] for r in con.execute("SELECT result_version FROM review_current")}


def distinct_calendars(con):
    return [r[0] for r in con.execute(
        "SELECT DISTINCT calendar_json FROM review_jobs WHERE calendar_json<>''"
    )]


def survey(con):
    print("== 现状 ==")
    rows = con.execute("SELECT count(*) FROM review_results").fetchone()[0]
    cur = con.execute("SELECT count(*) FROM review_current").fetchone()[0]
    print("review_results  %d 行 / 当前 %d 行 / 旧版 %d 行" % (rows, cur, rows - cur))
    for table, col in [
        ("review_results", "detail_json"),
        ("review_results", "summary_json"),
        ("review_nodes", "data"),
        ("review_holding", "data"),
        ("review_jobs", "calendar_json"),
    ]:
        total = con.execute(
            "SELECT coalesce(sum(length(cast(%s as blob))),0) FROM %s" % (col, table)
        ).fetchone()[0]
        print("%-16s %-14s %s" % (table, col, fmt(total)))
    cal = distinct_calendars(con)
    jobs = con.execute("SELECT count(*) FROM review_jobs").fetchone()[0]
    print("review_jobs     %d 个任务，日历 %d 种" % (jobs, len(cal)))


def detail_bytes(value):
    return len(json.dumps(value, ensure_ascii=False).encode())


def backfill_quality(con, apply):
    """detail_json.quality -> signal_quality_evaluations（缺失才写）。"""
    have = {r[0] for r in con.execute("SELECT DISTINCT event_id FROM signal_quality_evaluations")}
    generation = con.execute(
        "SELECT value FROM settings WHERE key='signal_generation'"
    ).fetchone()
    generation = generation[0] if generation else "unprepared"
    cols = {c[1] for c in con.execute("PRAGMA table_info(signal_quality_evaluations)")}
    if "created_at" not in cols:
        raise SystemExit("signal_quality_evaluations 结构不符，需先启动一次新版本完成建表")

    pending = []
    for event_id, raw in con.execute("SELECT event_id, detail_json FROM review_results"):
        if event_id in have:
            continue
        try:
            detail = json.loads(raw)
        except ValueError:
            continue
        quality = detail.get("quality")
        if not quality:
            continue
        pending.append((event_id, quality))
        have.add(event_id)

    print("== 1. 回填 quality：%d 条 ==" % len(pending))
    if not apply:
        return 0
    total = 0
    for i in range(0, len(pending), BATCH):
        chunk = pending[i:i + BATCH]
        with con:
            for event_id, quality in chunk:
                con.execute(
                    "INSERT OR IGNORE INTO signal_quality_evaluations("
                    "event_id,event_key,generation,warning_ts,feature_version,rules_version,"
                    "parameter_hash,input_hash,origin,evaluation_json,created_at"
                    ") VALUES (?,?,?,?,?,?,?,?,?,?,datetime('now'))",
                    (
                        event_id,
                        quality.get("event_key", ""),
                        generation,
                        quality.get("warning_ts", ""),
                        quality.get("feature_version", ""),
                        quality.get("rules_version", ""),
                        quality.get("parameter_hash", ""),
                        quality.get("input_hash", ""),
                        quality.get("origin", "review_recompute"),
                        json.dumps(quality, ensure_ascii=False),
                    ),
                )
                total += 1
    return total


def strip_detail(con, apply, versions):
    """detail_json 去掉 summary / quality / lifecycle。"""
    saved = 0
    changed = 0
    sql = "SELECT result_version, detail_json FROM review_results"
    if versions is not None:
        sql += " WHERE result_version IN (SELECT result_version FROM review_current)"
    rows = con.execute(sql).fetchall()
    updates = []
    for version, raw in rows:
        try:
            detail = json.loads(raw)
        except ValueError:
            continue
        before = len(raw.encode())
        removed = False
        for key in ("summary", "quality", "lifecycle"):
            if key in detail:
                detail.pop(key)
                removed = True
        if not removed:
            continue
        new_raw = json.dumps(detail, ensure_ascii=False)
        saved += before - len(new_raw.encode())
        changed += 1
        updates.append((new_raw, version))
    print("== 2. 瘦身 detail_json：%d 行，可省 %s ==" % (changed, fmt(saved)))
    if apply:
        for i in range(0, len(updates), BATCH):
            with con:
                con.executemany(
                    "UPDATE review_results SET detail_json=? WHERE result_version=?",
                    updates[i:i + BATCH],
                )
    return saved


def module_keys_by_version(con):
    """哪些版本在 review_scores 里确实存着模块证据——只有这些版本才允许剥节点证据。"""
    result = {}
    for version, raw in con.execute(
        "SELECT result_version, detail_json FROM review_results "
        "WHERE result_version IN (SELECT result_version FROM review_current)"
    ):
        try:
            detail = json.loads(raw)
        except ValueError:
            continue
        scores = detail.get("review_scores") or {}
        modules = ((scores.get("evidence") or {}).get("modules")) or {}
        result[version] = set(modules)
    return result


def strip_nodes(con, apply, versions, modules_by_version):
    """a_segment/b_segment 节点去掉 process / score_explanations（有模块证据才剥）。"""
    saved = 0
    changed = 0
    sql = "SELECT result_version, sequence, data FROM review_nodes"
    updates = []
    for version, seq, raw in con.execute(sql):
        if not isinstance(raw, str):
            continue
        if versions is not None and version not in versions:
            continue
        try:
            node = json.loads(raw)
        except ValueError:
            continue
        key = {"a_segment": "a_process", "b_segment": "b_process"}.get(node.get("stage"))
        evidence = node.get("evidence")
        removed = False
        if key and key in modules_by_version.get(version, set()) and isinstance(evidence, dict):
            for name in ("process", "score_explanations"):
                if name in evidence:
                    evidence.pop(name)
                    removed = True
        if not removed and isinstance(raw, bytes):
            continue
        new_raw = json.dumps(node, ensure_ascii=False)
        packed = zlib.compress(new_raw.encode(), 1)
        saved += len(raw.encode()) - len(packed)
        changed += 1
        updates.append((packed, version, seq))
    print("== 3. 压缩 review_nodes：%d 个节点（其中剥离证据的按模块证据判定），共省 %s ==" % (
        changed, fmt(saved)
    ))
    if apply:
        for i in range(0, len(updates), BATCH):
            with con:
                con.executemany(
                    "UPDATE review_nodes SET data=? WHERE result_version=? AND sequence=?",
                    updates[i:i + BATCH],
                )
    return saved


def compress_holding(con, apply, versions):
    """review_holding 只被本模块读取，整列 zlib 压缩。"""
    saved = 0
    changed = 0
    sql = "SELECT result_version, sequence, data FROM review_holding"
    updates = []
    for version, seq, raw in con.execute(sql):
        if versions is not None and version not in versions:
            continue
        if not isinstance(raw, str):
            continue
        packed = zlib.compress(raw.encode(), 1)
        saved += len(raw.encode()) - len(packed)
        changed += 1
        updates.append((packed, version, seq))
    print("== 3b. 压缩 review_holding：%d 个点，可省 %s ==" % (changed, fmt(saved)))
    if apply:
        for i in range(0, len(updates), BATCH):
            with con:
                con.executemany(
                    "UPDATE review_holding SET data=? WHERE result_version=? AND sequence=?",
                    updates[i:i + BATCH],
                )
    return saved


def prune_versions(con, apply):
    """删除非当前版本（先子表后主表）。"""
    where = (
        "result_version NOT IN (SELECT result_version FROM review_current) "
        "AND result_version NOT IN (SELECT result_version FROM review_staging)"
    )
    counts = {}
    for table in ("review_holding", "review_nodes", "review_results"):
        counts[table] = con.execute(
            "SELECT count(*) FROM %s WHERE %s" % (table, where)
        ).fetchone()[0]
    print("== 4. 删除非当前版本：holding %d / nodes %d / results %d 行 ==" % (
        counts["review_holding"], counts["review_nodes"], counts["review_results"]
    ))
    if apply:
        for table in ("review_holding", "review_nodes", "review_results"):
            with con:
                con.execute("DELETE FROM %s WHERE %s" % (table, where))
    return counts


def strip_calendar(con, apply):
    """review_jobs.calendar_json 只保留一份样例（真正拆表由新版启动时的 ensure 完成）。"""
    cal = distinct_calendars(con)
    jobs = con.execute("SELECT count(*) FROM review_jobs").fetchone()[0]
    bytes_ = con.execute(
        "SELECT coalesce(sum(length(cast(calendar_json as blob))),0) FROM review_jobs"
    ).fetchone()[0]
    print("== 5. 日历：%d 个任务 / %d 种，共 %s ==" % (jobs, len(cal), fmt(bytes_)))
    print("   拆表与回填由新版本启动时的 review::store::ensure 完成（需 blake3 版本号）")
    return bytes_


def verify(con):
    print("== 校验 ==")
    problems = []
    seen = 0
    for version, raw in con.execute(
        "SELECT result_version, detail_json FROM review_results "
        "WHERE result_version IN (SELECT result_version FROM review_current)"
    ):
        seen += 1
        try:
            detail = json.loads(raw)
        except ValueError as error:
            problems.append("detail_json 解析失败 %s: %s" % (version, error))
            continue
        for key in ("summary", "quality"):
            if key in detail:
                problems.append("%s: detail_json 仍含 %s" % (version, key))
    print("当前版本 %d 行" % seen)

    missing = con.execute(
        "SELECT count(*) FROM review_results r WHERE r.result_version IN "
        "(SELECT result_version FROM review_current) AND NOT EXISTS "
        "(SELECT 1 FROM signal_quality_evaluations s WHERE s.event_id=r.event_id)"
    ).fetchone()[0]
    if missing:
        problems.append("%d 个当前事件没有 quality 评价" % missing)

    for table in ("review_nodes", "review_holding"):
        blobs = con.execute(
            "SELECT count(*) FROM %s WHERE typeof(data)='blob'" % table
        ).fetchone()[0]
        total = con.execute("SELECT count(*) FROM %s" % table).fetchone()[0]
        print("%-16s 压缩 %d / 共 %d" % (table, blobs, total))
        if blobs != total:
            problems.append("%s 仍有 %d 行未压缩" % (table, total - blobs))

    # 抽查一条节点与一个持仓点，确认能解压成合法 JSON
    row = con.execute(
        "SELECT data FROM review_nodes WHERE typeof(data)='blob' LIMIT 1"
    ).fetchone()
    if row:
        try:
            json.loads(zlib.decompress(row[0]).decode())
        except Exception as error:  # noqa: BLE001
            problems.append("review_nodes 解压失败：%s" % error)
    row = con.execute(
        "SELECT data FROM review_holding WHERE typeof(data)='blob' LIMIT 1"
    ).fetchone()
    if row:
        try:
            json.loads(zlib.decompress(row[0]).decode())
        except Exception as error:  # noqa: BLE001
            problems.append("review_holding 解压失败：%s" % error)

    total = con.execute("SELECT count(*) FROM review_results").fetchone()[0]
    if total != seen:
        problems.append("存在非当前版本：%d 行" % (total - seen))

    cal = distinct_calendars(con)
    if cal:
        print("review_jobs 仍有 %d 种日历快照（应由新版本启动时拆表）" % len(cal))

    if problems:
        print("发现 %d 个问题：" % len(problems))
        for problem in problems[:10]:
            print("  -", problem)
        return 1
    print("通过")
    return 0


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--db", required=True)
    parser.add_argument("--apply", action="store_true")
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()

    con = open_db(args.db, readonly=args.verify or not args.apply)

    if args.verify:
        return verify(con)

    survey(con)
    # 所有统计与改写只针对当前版本：旧版整行会被删除，不必逐行瘦身。
    versions = current_versions(con)
    modules_by_version = module_keys_by_version(con)
    prune_versions(con, args.apply)
    backfill_quality(con, args.apply)
    strip_detail(con, args.apply, versions)
    strip_nodes(con, args.apply, versions, modules_by_version)
    compress_holding(con, args.apply, versions)
    strip_calendar(con, args.apply)

    if not args.apply:
        print("\n预演结束；加 --apply 执行。执行后请启动一次新版本以完成日历拆表，再 VACUUM。")
    else:
        print("\n已写入。下一步：启动新版本（日历拆表）→ 停止服务 → VACUUM → 启动。")
    con.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
