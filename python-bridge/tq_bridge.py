"""
TianQin (TqSdk) Local HTTP Bridge Service for N-Trend.
Provides fast local REST API endpoints for real-time quotes, K-lines, and contract discovery.
"""

import argparse
import asyncio
from collections import deque
import datetime
import itertools
import json
import logging
import os
import queue
import re
import sys
import threading
import time
import uuid
from typing import Dict, List, Optional, Tuple

from aiohttp import web
from aiohttp.web_log import AccessLogger
import pandas as pd
from tqsdk import TqApi, TqAuth
from tqsdk.exceptions import TqTimeoutError

# Configure logging
# 默认 INFO。现场复现时用 NTREND_BRIDGE_LOG_LEVEL=DEBUG 启动，
# 访问日志与逐条回调都会恢复原始粒度。
logging.basicConfig(
    level=os.environ.get("NTREND_BRIDGE_LOG_LEVEL", "INFO").upper(),
    format="%(asctime)s [%(levelname)s] [TqBridge] %(message)s",
    datefmt="%Y-%m-%d %H:%M:%S",
)
logger = logging.getLogger("TqBridge")
SERVER_STARTED_AT = time.time()
SERVICE_NAME = "ntrend-tq-bridge"
STREAM_ID = uuid.uuid4().hex
MARKET_STALE_SECS = 15.0
RECONNECT_INITIAL_DELAY_SECS = 1.0
RECONNECT_MAX_DELAY_SECS = 30.0
TRACE_PRICE_GAP_PCT = 0.05
TRACE_HOLD_CHANGE_PCT = 0.20


def _trace_kline_sequence(
    layer: str,
    symbol: str,
    tq_symbol: str,
    period: str,
    requested: int,
    rows: list,
    cache_hit=None,
    raw_text_len=None,
):
    """记录跨边界 K 线摘要，并标记相邻异常跳变。"""
    first = rows[0].get("datetime") if rows else None
    last = rows[-1].get("datetime") if rows else None
    logger.info(
        "KLINE_TRACE layer=%s symbol=%s tq_symbol=%s period=%s requested=%s rows=%s "
        "first=%s last=%s cache_hit=%s raw_text_len=%s",
        layer,
        symbol,
        tq_symbol,
        period,
        requested,
        len(rows),
        first,
        last,
        cache_hit,
        raw_text_len,
    )

    if period not in {"5m", "5"}:
        return

    for previous, current in zip(rows, rows[1:]):
        previous_close = float(previous.get("close") or 0.0)
        current_open = float(current.get("open") or 0.0)
        previous_hold = float(previous.get("hold") or 0.0)
        current_hold = float(current.get("hold") or 0.0)
        price_gap_pct = abs(current_open - previous_close) / max(abs(previous_close), 1.0)
        hold_change_pct = abs(current_hold - previous_hold) / max(abs(previous_hold), 1.0)
        if price_gap_pct >= TRACE_PRICE_GAP_PCT or hold_change_pct >= TRACE_HOLD_CHANGE_PCT:
            logger.info(
                "KLINE_ANOMALY layer=%s symbol=%s tq_symbol=%s period=%s "
                "prev_ts=%s prev_close=%.8g prev_hold=%.8g ts=%s open=%.8g close=%.8g "
                "hold=%.8g price_gap_pct=%.6f hold_change_pct=%.6f",
                layer,
                symbol,
                tq_symbol,
                period,
                previous.get("datetime"),
                previous_close,
                previous_hold,
                current.get("datetime"),
                current_open,
                float(current.get("close") or 0.0),
                current_hold,
                price_gap_pct,
                hold_change_pct,
            )


class BridgeCommandTimeout(TimeoutError):
    pass


class BridgeQueueFull(RuntimeError):
    pass

# --- Variety to Exchange Mapping ---
SHFE_VARIETIES = {"rb", "hc", "fu", "bu", "ru", "sp", "cu", "al", "zn", "pb", "ni", "sn", "au", "ag", "ss", "br", "ao", "wr"}
DCE_VARIETIES = {"m", "y", "a", "b", "p", "c", "cs", "jd", "l", "v", "pp", "j", "jm", "i", "eg", "eb", "pg", "lh", "rr", "fb", "bb"}
CZCE_VARIETIES = {"SR", "CF", "TA", "OI", "RM", "MA", "FG", "SA", "UR", "SF", "SM", "AP", "CJ", "PK", "SH", "PX", "PF", "WH", "RI", "JR", "LR", "PM", "RS", "CY", "ZC"}
CFFEX_VARIETIES = {"IF", "IH", "IC", "IM", "TF", "T", "TS", "TL"}
INE_VARIETIES = {"sc", "lu", "nr", "bc", "ec"}
GFEX_VARIETIES = {"si", "lc", "ps"}

VARIETY_TO_EXCHANGE = {}
for v in SHFE_VARIETIES:
    VARIETY_TO_EXCHANGE[v.upper()] = "SHFE"
for v in DCE_VARIETIES:
    VARIETY_TO_EXCHANGE[v.upper()] = "DCE"
for v in CZCE_VARIETIES:
    VARIETY_TO_EXCHANGE[v.upper()] = "CZCE"
for v in CFFEX_VARIETIES:
    VARIETY_TO_EXCHANGE[v.upper()] = "CFFEX"
for v in INE_VARIETIES:
    VARIETY_TO_EXCHANGE[v.upper()] = "INE"
for v in GFEX_VARIETIES:
    VARIETY_TO_EXCHANGE[v.upper()] = "GFEX"

# Chinese variety name dictionary for fallback
VARIETY_NAMES = {
    "RB": "螺纹钢", "HC": "热轧卷板", "FU": "燃料油", "BU": "石油沥青", "RU": "天然橡胶", "SP": "纸浆",
    "CU": "阴极铜", "AL": "铝", "ZN": "锌", "PB": "铅", "NI": "镍", "SN": "锡", "AU": "黄金", "AG": "白银",
    "SS": "不锈钢", "BR": "丁二烯橡胶", "AO": "氧化铝", "WR": "线材",
    "M": "豆粕", "Y": "豆油", "A": "豆一", "B": "豆二", "P": "棕榈油", "C": "玉米", "CS": "玉米淀粉",
    "JD": "鸡蛋", "L": "塑料", "V": "PVC", "PP": "聚丙烯", "J": "焦炭", "JM": "焦煤", "I": "铁矿石",
    "EG": "乙二醇", "EB": "苯乙烯", "PG": "液化石油气", "LH": "生猪",
    "SR": "白糖", "CF": "棉花", "TA": "PTA", "OI": "菜油", "RM": "菜粕", "MA": "甲醇", "FG": "玻璃",
    "SA": "纯碱", "UR": "尿素", "SF": "硅铁", "SM": "锰硅", "AP": "苹果", "CJ": "红枣", "PK": "花生",
    "SH": "烧碱", "PX": "对二甲苯", "PF": "短纤",
    "IF": "沪深300股指", "IH": "上证50股指", "IC": "中证500股指", "IM": "中证1000股指",
    "TF": "5年期国债", "T": "10年期国债", "TS": "2年期国债", "TL": "30年期国债",
    "SC": "原油", "LU": "低硫燃料油", "NR": "20号胶", "BC": "国际铜", "EC": "集运指数(欧线)",
    "SI": "工业硅", "LC": "碳酸锂", "PS": "多晶硅",
}


class SymbolMapper:
    """Handles symbol mapping between Sina/generic formats and TqSdk formats."""

    @staticmethod
    def parse_code(code: str) -> Tuple[str, str, str]:
        """
        Parses a symbol like 'RB0' or 'RB2605' or 'SHFE.rb2605' or 'KQ.m@SHFE.rb'
        Returns (exchange, variety_upper, tq_symbol)
        """
        raw = code.strip()
        if "@" in raw:
            # KQ.m@SHFE.rb -> exchange=SHFE, variety=RB
            parts = raw.split("@")
            ex_var = parts[1].split(".")
            exchange = ex_var[0].upper()
            var = ex_var[1].upper()
            return exchange, var, raw
        elif "." in raw:
            # SHFE.rb2605 -> exchange=SHFE, variety=RB
            parts = raw.split(".")
            exchange = parts[0].upper()
            var_match = re.match(r"^([a-zA-Z]+)", parts[1])
            var = var_match.group(1).upper() if var_match else parts[1].upper()
            return exchange, var, raw

        # Standard generic code (e.g. RB0, RB2605, IF0, MA609)
        clean = raw.upper()
        match = re.match(r"^([A-Z]+)(\d*)$", clean)
        if not match:
            return "", clean, clean

        variety = match.group(1)
        suffix = match.group(2)
        exchange = VARIETY_TO_EXCHANGE.get(variety, "")

        if not exchange:
            # Try 1-letter or 2-letter prefix fallback
            if len(variety) > 1 and variety[:1] in VARIETY_TO_EXCHANGE:
                exchange = VARIETY_TO_EXCHANGE[variety[:1]]
                suffix = variety[1:] + suffix
                variety = variety[:1]
            elif len(variety) > 2 and variety[:2] in VARIETY_TO_EXCHANGE:
                exchange = VARIETY_TO_EXCHANGE[variety[:2]]
                suffix = variety[2:] + suffix
                variety = variety[:2]

        if not exchange:
            # 未知映射不能猜成上期所，否则会为错误合约生成“闭合证明”。
            return "", variety, clean

        # If suffix is "0" or empty -> Continuous Main Contract
        if suffix == "0" or suffix == "":
            var_part = variety if exchange in ["CZCE", "CFFEX"] else variety.lower()
            tq_symbol = f"KQ.m@{exchange}.{var_part}"
        else:
            # 郑商所 CZCE 合约为 3 位 YMM (如 CJ701)，外部常传入 4 位 YYYYMM (如 CJ2701)
            # 需将 4 位压缩为 3 位，避免查询 CZCE.CJ2701 这类不存在合约。
            normalized_suffix = suffix
            if exchange == "CZCE" and len(suffix) == 4 and suffix.isdigit():
                normalized_suffix = suffix[1:]  # 2701 -> 701, 2605 -> 605
            var_part = variety if exchange in ["CZCE", "CFFEX"] else variety.lower()
            tq_symbol = f"{exchange}.{var_part}{normalized_suffix}"

        return exchange, variety, tq_symbol

    @staticmethod
    def to_generic(tq_symbol: str) -> str:
        """Converts TqSdk symbol back to generic code like RB0 or RB2605."""
        if "@" in tq_symbol:
            # KQ.m@SHFE.rb -> RB0
            parts = tq_symbol.split("@")
            var = parts[1].split(".")[1].upper()
            return f"{var}0"
        elif "." in tq_symbol:
            # SHFE.rb2605 -> RB2605
            code = tq_symbol.split(".")[1].upper()
            return code
        return tq_symbol


def _copy_http_klines(serial, count):
    """Keep SDK frames private and leave all live subscriptions untouched."""
    if 0 < count < len(serial):
        tail = serial.iloc[-count:]
        # handle_kline fills a forming bar, drops missing closes, THEN takes
        # the tail. A gap can pull older rows into the response.
        if not tail["close"].isna().any():
            return tail.copy()
    return serial.copy()


class TqDataWorker:
    """Dedicated background worker thread running TqApi event loop."""

    def __init__(self, account: str, password: str):
        self.account = account
        self.password = password
        self.running = False
        self.api: Optional[TqApi] = None
        self.thread: Optional[threading.Thread] = None
        self.quotes = {}
        self.klines = {}
        self.kline_meta = {}
        self.trading_statuses = {}
        self.quotes_lock = threading.Lock()
        self.cmd_queue = queue.Queue(maxsize=256)
        self.command_ids = itertools.count(1)
        self.connected = False
        self.reconnecting = False
        self.reconnect_requested = threading.Event()
        self.last_transport_error: Optional[str] = None
        self.startup_error: Optional[str] = None
        self.last_update_time = 0.0
        self.last_market_event_at = 0.0
        self.last_close_check_at = 0.0
        self.quote_symbols = set()
        self.subscription_specs = {}
        self.execution_symbols = {}
        self.execution_stream_id = STREAM_ID
        self.execution_events = deque(maxlen=4096)
        self.execution_seq = 0
        self.execution_latest = {}
        self.execution_books = {}
        self.events = deque(maxlen=2048)
        self.events_lock = threading.Lock()
        self.next_event_id = itertools.count(1)
        self.emitted_bars = set()
        self.emitted_bar_order = deque()

    def start(self):
        self.running = True
        self.thread = threading.Thread(target=self._run, daemon=True)
        self.thread.start()

    def stop(self):
        self.running = False
        self.reconnect_requested.set()
        if self.thread:
            self.thread.join(timeout=3.0)

    def _run(self):
        if not self._connect_and_restore(initial=True):
            return

        while self.running:
            try:
                if self.reconnect_requested.is_set():
                    self._reconnect_until_ready()
                    continue

                # 每轮最多处理少量命令，随后必须泵一次 TqApi；否则一波 HTTP 请求会
                # 长时间饿死 WebSocket，健康检查误判为心跳超时。
                for _ in range(8):
                    try:
                        request_id, cmd, args, resp_q, queued_at, expires_at, cancelled = self.cmd_queue.get_nowait()
                    except queue.Empty:
                        break

                    started_at = time.monotonic()
                    if cancelled.is_set() or started_at >= expires_at:
                        logger.warning("Discarding expired command id=%s cmd=%s", request_id, cmd)
                        continue
                    try:
                        res = self._handle_cmd(cmd, args)
                        if not cancelled.is_set():
                            resp_q.put_nowait((True, res))
                    except Exception as ex:
                        logger.exception("Error executing command id=%s cmd=%s", request_id, cmd)
                        if self._is_transport_error(ex):
                            self._request_reconnect(
                                f"{type(ex).__name__}: {self._safe_error(ex)}"
                            )
                        if not cancelled.is_set():
                            resp_q.put_nowait((False, f"{type(ex).__name__}: {ex}"))
                    finally:
                        if cmd == "get_kline":
                            logger.info(
                                "[TQ_KLINE_COMMAND] id=%s symbol=%s period_s=%s queue_ms=%.1f command_ms=%.1f",
                                request_id,
                                args.get("tq_symbol", "-"),
                                args.get("duration_seconds", "-"),
                                (started_at - queued_at) * 1000,
                                (time.monotonic() - started_at) * 1000,
                            )

                if self.reconnect_requested.is_set():
                    continue

                # Pump TqApi event loop
                self._pump_update(time.time() + 0.05)
                self._expire_session_candidates()
            except Exception as e:
                logger.error("Error in TqApi worker loop: %s", e)
                self._request_reconnect(f"{type(e).__name__}: {self._safe_error(e)}")

        self._close_api()

    @staticmethod
    def _safe_error(error: Exception) -> str:
        return str(error).replace("\n", " ")[:500]

    @staticmethod
    def _is_transport_error(error: Exception) -> bool:
        if isinstance(error, TqTimeoutError):
            return True
        text = str(error).lower()
        return any(
            marker in text
            for marker in (
                "websocket",
                "connection",
                "disconnected",
                "timed out",
                "timeout",
                "连接失败",
                "连接断开",
                "超时",
            )
        )

    def _request_reconnect(self, reason: str):
        if not self.reconnect_requested.is_set():
            logger.warning("TqApi connection is unhealthy; scheduling reconnect: %s", reason)
        self.last_transport_error = reason
        self.connected = False
        self.reconnecting = True
        self.reconnect_requested.set()

    def _close_api(self):
        api = self.api
        self.api = None
        self.connected = False
        if api:
            try:
                api.close()
            except Exception as error:
                logger.debug("TqApi close failed during reconnect: %s", error)

    def _clear_runtime_state(self):
        # 旧 TqApi 的对象不能跨 WebSocket 会话复用，否则会把失效序列当成有效缓存。
        self.quotes.clear()
        self.klines.clear()
        self.kline_meta.clear()
        self.trading_statuses.clear()
        # The SDK cannot recover every execution quote from the old WebSocket.
        # Retrying an HTTP poll keeps this ID; reconnecting the SDK rotates it.
        with self.events_lock:
            self.execution_stream_id = uuid.uuid4().hex
            self.execution_events.clear()
            self.execution_seq = 0
            self.execution_latest.clear()
            self.execution_books.clear()
        self.last_market_event_at = 0.0
        self.last_update_time = time.time()

    def _connect_and_restore(self, initial: bool = False) -> bool:
        if not initial:
            self._close_api()
            self._clear_runtime_state()

        try:
            logger.info("Starting TqApi connection with account: %s", self.account)
            self.api = TqApi(auth=TqAuth(self.account, self.password))
            self._restore_subscriptions()
            self.connected = True
            self.reconnecting = False
            self.reconnect_requested.clear()
            self.startup_error = None
            self.last_transport_error = None
            logger.info(
                "TqApi WebSocket connection established and subscriptions restored "
                "(quotes=%d klines=%d)",
                len(self.quote_symbols),
                len(self.subscription_specs),
            )
            return True
        except Exception as error:
            message = f"{type(error).__name__}: {self._safe_error(error)}"
            if self.password:
                message = message.replace(self.password, "***")
            self.startup_error = message
            self.last_transport_error = message
            self.connected = False
            self.reconnecting = not initial
            self._close_api()
            logger.error("Failed to initialize/reconnect TqApi: %s", message)
            return False

    def _reconnect_until_ready(self):
        self.reconnect_requested.clear()
        delay = RECONNECT_INITIAL_DELAY_SECS
        while self.running:
            if self._connect_and_restore(initial=False):
                return
            logger.warning("TqApi reconnect failed; retrying in %.1fs", delay)
            if self.reconnect_requested.wait(delay) and not self.running:
                return
            self.reconnect_requested.clear()
            delay = min(delay * 2.0, RECONNECT_MAX_DELAY_SECS)

    def _restore_subscriptions(self):
        for tq_symbol in sorted(self.quote_symbols):
            self.quotes[tq_symbol] = self.api.get_quote(tq_symbol)

        created = []
        for key, spec in list(self.subscription_specs.items()):
            try:
                self._prepare_subscription(spec)
                created.append(key)
            except Exception as error:
                if self._is_transport_error(error):
                    raise
                self.subscription_specs.pop(key, None)
                logger.warning(
                    "Skip restoring subscription %s -> %s: %s",
                    spec["symbol"],
                    spec["tq_symbol"],
                    self._safe_error(error),
                )

        if created:
            self._finalize_subscriptions(created)

    def _prepare_subscription(self, spec: dict):
        key = (spec["tq_symbol"], spec["duration_seconds"])
        self.klines[key] = self.api.get_kline_serial(
            spec["tq_symbol"],
            duration_seconds=spec["duration_seconds"],
            data_length=max(spec["data_length"], 1000),
        )
        if spec["tq_symbol"] not in self.quotes:
            self.quotes[spec["tq_symbol"]] = self.api.get_quote(spec["tq_symbol"])
        self.kline_meta[key] = {
            "symbol": spec["symbol"],
            "tq_symbol": spec["tq_symbol"],
            "period": spec["period"],
            "duration": spec["duration_seconds"],
            "initialized": False,
            "last_datetime": None,
            "last_trade_status": None,
            "session_candidate": None,
            "status_symbol": None,
        }

    def _finalize_subscriptions(self, created):
        # 全部序列创建后统一驱动，避免逐品种冷启动时重复等待。
        adaptive_deadline = max(8.0, min(30.0, 0.9 * len(created) + 8.0))
        deadline = time.time() + adaptive_deadline
        while time.time() < deadline:
            ready = all(
                len(self.klines[key]) > 1
                and not pd.isna(self.klines[key].iloc[-1]["close"])
                for key in created
            )
            if ready:
                break
            self._pump_update(time.time() + 0.05)

        ready_symbols = []
        for key in created:
            klines = self.klines.get(key)
            meta = self.kline_meta.get(key)
            if klines is None or meta is None:
                continue
            quote = self.quotes.get(meta["tq_symbol"])
            underlying = str(getattr(quote, "underlying_symbol", "") or "")
            status_symbol = underlying or meta["tq_symbol"]
            if status_symbol not in self.trading_statuses:
                try:
                    self.trading_statuses[status_symbol] = self.api.get_trading_status(status_symbol)
                except Exception as error:
                    logger.warning(
                        "Trading status unavailable for %s (%s)",
                        meta["symbol"],
                        status_symbol,
                    )
            meta["status_symbol"] = status_symbol if status_symbol in self.trading_statuses else None
            if (
                not meta.get("initialized")
                and len(klines) > 1
                and not pd.isna(klines.iloc[-1]["datetime"])
            ):
                meta["last_datetime"] = int(klines.iloc[-1]["datetime"])
                status = self.trading_statuses.get(meta.get("status_symbol"))
                meta["last_trade_status"] = getattr(status, "trade_status", None)
                meta["initialized"] = True
            if meta.get("initialized"):
                ready_symbols.append(meta["symbol"])
        return ready_symbols

    def _pump_update(self, deadline: float) -> bool:
        """推进一次 TqApi，并保证任何调用点都不会绕过闭合事件检测。"""
        updated = self.api.wait_update(deadline=deadline)
        self.last_update_time = time.time()
        if updated:
            self.last_market_event_at = time.time()
            self._publish_execution_quotes()
        # Session closure must progress even when there are no post-close ticks.
        if updated or time.monotonic() - self.last_close_check_at >= 1.0:
            self.last_close_check_at = time.monotonic()
            self._detect_closed_bars()
        return updated

    def _publish_execution_quotes(self):
        books = {}
        for code, tq_symbol in list(self.execution_symbols.items()):
            source = self.quotes.get(tq_symbol)
            if source is None:
                continue
            actual = tq_symbol
            if tq_symbol.startswith("KQ."):
                actual = str(getattr(source, "underlying_symbol", "") or "")
            # Continuous/index prices are never relabelled as executable books.
            # An unresolved/rolled alias emits an invalid quote to invalidate its
            # former book; the new actual SDK subscription supplies all prices.
            if re.fullmatch(r"[A-Z]+\.[A-Za-z]+[0-9]{3,4}", actual or ""):
                if actual not in self.quotes:
                    self.quote_symbols.add(actual)
                    self.quotes[actual] = self.api.get_quote(actual)
                data = execution_quote(self.quotes[actual], actual)
                data["underlying_symbol"] = actual
            else:
                data = execution_quote(None, "")
            key = actual if data["instrument_id"] else "unresolved:" + code
            entry = books.setdefault(key, {"code": code, "codes": [], "quote": data})
            entry["codes"].append(code)
        with self.events_lock:
            for key, entry in books.items():
                for code in entry["codes"]:
                    self.execution_latest[code] = entry["quote"]
                previous = self.execution_books.get(key)
                # Aliases of one SDK book share one tick. Adding an alias must
                # not fabricate a next quote for the strategy's entry gate.
                if previous is None or previous["quote"] != entry["quote"]:
                    self.execution_seq += 1
                    self.execution_events.append({"id": self.execution_seq, **entry})
            self.execution_books = books

    def _handle_cmd(self, cmd: str, args: dict):
        if cmd == "subscribe_execution":
            self.execution_symbols.update(args["mapping"])
            result = self._handle_cmd("subscribe_quotes", {"tq_symbols": list(args["mapping"].values())})
            self._publish_execution_quotes()
            return result
        if cmd == "subscribe_quotes":
            tq_symbols = args["tq_symbols"]
            self.quote_symbols.update(tq_symbols)
            new_sub = False
            for sym in tq_symbols:
                if sym not in self.quotes:
                    self.quotes[sym] = self.api.get_quote(sym)
                    new_sub = True
            if new_sub:
                t0 = time.time()
                while time.time() - t0 < 0.8:
                    self._pump_update(time.time() + 0.05)
                    if any(sym in self.quotes and not pd.isna(self.quotes[sym].last_price) for sym in tq_symbols):
                        break
            return self.quotes

        elif cmd == "get_kline":
            tq_symbol = args["tq_symbol"]
            duration = args["duration_seconds"]
            data_length = args["data_length"]
            key = (tq_symbol, duration)
            cache_hit = key in self.klines

            if cache_hit:
                klines = self.klines[key]
                if len(klines) < data_length:
                    klines = self.api.get_kline_serial(tq_symbol, duration_seconds=duration, data_length=data_length)
                    self.klines[key] = klines
            else:
                # Subscribe to kline serial with a generous buffer
                klines = self.api.get_kline_serial(tq_symbol, duration_seconds=duration, data_length=max(data_length, 1000))
                self.klines[key] = klines

            # If already populated with valid data, return immediately without blocking!
            if len(klines) > 0 and not pd.isna(klines.iloc[-1]["close"]):
                logger.info(
                    "KLINE_CACHE tq_symbol=%s duration=%s requested=%s cache_hit=%s rows=%s",
                    tq_symbol, duration, data_length, cache_hit, len(klines),
                )
                return klines.copy()

            # Otherwise wait briefly for initial data download
            t0 = time.time()
            max_wait = 0.05 if cache_hit else 0.15
            while time.time() - t0 < max_wait:
                self._pump_update(time.time() + 0.02)
                if len(klines) > 0 and not pd.isna(klines.iloc[-1]["close"]):
                    break
            logger.info(
                "KLINE_CACHE tq_symbol=%s duration=%s requested=%s cache_hit=%s rows=%s waited=true",
                tq_symbol, duration, data_length, cache_hit, len(klines),
            )
            return klines.copy()

        elif cmd == "get_cached_kline":
            tq_symbol = args["tq_symbol"]
            duration = args["duration_seconds"]
            data_length = args["data_length"]
            key = (tq_symbol, duration)
            klines = self.klines.get(key)
            if (
                klines is not None
                and len(klines) >= data_length
                and not pd.isna(klines.iloc[-1]["close"])
            ):
                return _copy_http_klines(klines, data_length)
            return None

        elif cmd == "subscribe_klines":
            subscriptions = args["subscriptions"]
            data_length = args.get("data_length", 1000)
            created = []
            failed = []
            for sub in subscriptions:
                generic_symbol = sub["symbol"]
                tq_symbol = sub["tq_symbol"]
                duration = sub["duration_seconds"]
                period = sub["period"]
                key = (tq_symbol, duration)
                spec = {
                    "symbol": generic_symbol,
                    "tq_symbol": tq_symbol,
                    "duration_seconds": duration,
                    "period": period,
                    "data_length": data_length,
                }
                self.subscription_specs[key] = spec
                try:
                    if key not in self.klines or key not in self.kline_meta:
                        self._prepare_subscription(spec)
                    created.append(key)
                except Exception as error:
                    is_transport_error = self._is_transport_error(error)
                    if is_transport_error:
                        self._request_reconnect(
                            f"{type(error).__name__}: {self._safe_error(error)}"
                        )
                    else:
                        # 无效合约不应被永久带入后续重连恢复列表。
                        self.subscription_specs.pop(key, None)
                    # 单品种异常仅记为 subscription_missing，不污染整批。
                    logger.warning(
                        "Skip invalid subscription %s -> %s: %s",
                        generic_symbol, tq_symbol, self._safe_error(error),
                    )
                    failed.append(generic_symbol)
                    # 清理半初始化状态，避免残留 key 影响后续重试
                    self.klines.pop(key, None)
                    self.kline_meta.pop(key, None)
                    continue

            ready_symbols = self._finalize_subscriptions(created) if created else []
            if failed:
                logger.warning(
                    "[FAST_PATH] subscription_missing=%s fallback=legacy (invalid instrument isolated)",
                    failed,
                )
            return {"stream_id": STREAM_ID, "subscribed": ready_symbols, "failed": failed}

        elif cmd == "ping":
            return "pong"

        elif cmd == "search":
            keyword = args["keyword"].strip().upper()
            # Find matching symbols
            return self._search_symbols(keyword)

        elif cmd == "get_trading_calendar":
            start_dt = args.get("start_dt")
            end_dt = args.get("end_dt")
            if isinstance(start_dt, str) and start_dt.strip():
                start_dt = datetime.datetime.strptime(start_dt.strip(), "%Y-%m-%d").date()
            else:
                start_dt = None
            if isinstance(end_dt, str) and end_dt.strip():
                end_dt = datetime.datetime.strptime(end_dt.strip(), "%Y-%m-%d").date()
            else:
                end_dt = None

            try:
                from tqsdk.api import _init_chinese_rest_days
                first_date, latest_date = _init_chinese_rest_days()
            except Exception:
                first_date = datetime.date(2003, 1, 1)
                latest_date = datetime.date(2026, 12, 31)

            today = datetime.date.today()
            if not start_dt or start_dt < first_date:
                start_dt = max(first_date, datetime.date(today.year - 1, 1, 1))
            if not end_dt or end_dt > latest_date:
                end_dt = latest_date
            if start_dt > end_dt:
                start_dt = first_date

            cal = self.api.get_trading_calendar(start_dt=start_dt, end_dt=end_dt)
            results = []
            for _, row in cal.iterrows():
                d_val = row["date"]
                d_str = d_val.strftime("%Y-%m-%d") if hasattr(d_val, "strftime") else str(d_val)
                results.append({"date": d_str, "trading": bool(row["trading"])})
            return results

        return None

    @staticmethod
    def _row_to_bar(row, duration: int) -> dict:
        ts_sec = float(row["datetime"]) / 1e9
        dt_start = datetime.datetime.fromtimestamp(ts_sec, tz=datetime.timezone.utc)
        dt_end = dt_start + datetime.timedelta(seconds=duration)
        hold_val = row.get("close_oi", row.get("open_oi", 0.0))
        if pd.isna(hold_val):
            hold_val = 0.0
        return {
            "datetime": dt_end.astimezone().strftime("%Y-%m-%d %H:%M:%S"),
            "open": float(row["open"]),
            "high": float(row["high"]),
            "low": float(row["low"]),
            "close": float(row["close"]),
            "volume": float(row["volume"]),
            "hold": float(hold_val),
        }

    def _emit_closed_bar(self, meta: dict, row, proof: str, next_row=None):
        bar = self._row_to_bar(row, meta["duration"])
        dedup_key = (meta["symbol"], meta["period"], bar["datetime"])
        if dedup_key in self.emitted_bars:
            return
        if not all(pd.notna(row.get(k)) for k in ("open", "high", "low", "close")):
            return

        next_bar_start = None
        if next_row is not None:
            next_ts = float(next_row["datetime"]) / 1e9
            next_bar_start = datetime.datetime.fromtimestamp(
                next_ts, tz=datetime.timezone.utc
            ).astimezone().strftime("%Y-%m-%d %H:%M:%S")
        quote = self.quotes.get(meta["tq_symbol"])
        market_time = str(getattr(quote, "datetime", "") or "")
        now = time.time()
        event = {
            "event_id": next(self.next_event_id),
            "event_type": "bar_closed",
            "source": "tqsdk",
            "proof": proof,
            "symbol": meta["symbol"],
            "tq_symbol": meta["tq_symbol"],
            "period": meta["period"],
            "bar_end": bar["datetime"],
            "next_bar_start": next_bar_start,
            "kline": bar,
            "market_event_time": market_time,
            "emitted_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
            "event_lag_ms": max(0, int((now - self.last_market_event_at) * 1000)),
        }
        with self.events_lock:
            self.events.append(event)
        self.emitted_bars.add(dedup_key)
        self.emitted_bar_order.append(dedup_key)
        while len(self.emitted_bars) > 4096:
            self.emitted_bars.discard(self.emitted_bar_order.popleft())
        logger.info(
            "[TQ_BAR_CLOSED] %s 5m_end=%s proof=%s event_lag=%dms",
            meta["symbol"], bar["datetime"], proof, event["event_lag_ms"],
        )

    @staticmethod
    def _is_expected_session_end(quote, bar_end: str) -> bool:
        trading_time = getattr(quote, "trading_time", None)
        if not trading_time:
            return False
        expected = set()
        try:
            for group in ("day", "night"):
                intervals = trading_time.get(group, [])
                for interval in intervals:
                    if len(interval) >= 2:
                        expected.add(str(interval[1])[:8])
        except Exception:
            return False
        return bar_end[11:19] in expected

    def _detect_closed_bars(self):
        for key, meta in list(self.kline_meta.items()):
            if not meta.get("initialized"):
                continue
            klines = self.klines.get(key)
            if klines is None or len(klines) < 2:
                continue
            latest_dt = int(klines.iloc[-1]["datetime"])
            datetime_changed = self.api.is_changing(klines.iloc[-1], "datetime")
            if datetime_changed or latest_dt != meta.get("last_datetime"):
                self._emit_closed_bar(
                    meta,
                    klines.iloc[-2],
                    "next_bar_started",
                    klines.iloc[-1],
                )
                meta["last_datetime"] = latest_dt
                meta["session_candidate"] = None

            status_obj = self.trading_statuses.get(meta.get("status_symbol"))
            current_status = getattr(status_obj, "trade_status", None)
            previous_status = meta.get("last_trade_status")
            if current_status == "NOTRADING" and previous_status not in (None, "NOTRADING"):
                meta["session_candidate"] = {
                    "created": time.monotonic(),
                    "wait_updates": 0,
                }
            elif current_status == "NOTRADING" and meta.get("session_candidate"):
                candidate = meta["session_candidate"]
                candidate["wait_updates"] += 1
                quote = self.quotes.get(meta["tq_symbol"])
                bar = self._row_to_bar(klines.iloc[-1], meta["duration"])
                if (
                    candidate["wait_updates"] >= 1
                    and time.monotonic() - candidate["created"] <= 8.0
                    and self._is_expected_session_end(quote, bar["datetime"])
                    and time.time() - self.last_market_event_at <= MARKET_STALE_SECS
                ):
                    self._emit_closed_bar(meta, klines.iloc[-1], "session_not_trading")
                    meta["session_candidate"] = None
            meta["last_trade_status"] = current_status

            # Recovery after a missed status transition or a restart during a
            # break. Use the exchange-provided session end and the same 75s
            # settlement floor as Rust, never an ordinary stale intraday tail.
            if self.connected and not self.reconnecting and not self.reconnect_requested.is_set():
                bar = self._row_to_bar(klines.iloc[-1], meta["duration"])
                quote = self.quotes.get(meta["tq_symbol"])
                if self._settled_session_tail(quote, bar["datetime"], meta["duration"], time.time()):
                    self._emit_closed_bar(meta, klines.iloc[-1], "session_settled")

    @classmethod
    def _settled_session_tail(cls, quote, bar_end: str, duration: int, now: float) -> bool:
        if duration != 300 or not cls._is_expected_session_end(quote, bar_end):
            return False
        try:
            shanghai = datetime.timezone(datetime.timedelta(hours=8))
            end = datetime.datetime.strptime(bar_end, "%Y-%m-%d %H:%M:%S").replace(tzinfo=shanghai)
            return now - end.timestamp() >= 75.0
        except (ValueError, TypeError):
            return False

    def _expire_session_candidates(self):
        for meta in self.kline_meta.values():
            candidate = meta.get("session_candidate")
            if candidate and time.monotonic() - candidate["created"] > 8.0:
                logger.warning(
                    "[FAST_PATH_TIMEOUT] %s expected_session_close waited=8000ms fallback=legacy",
                    meta["symbol"],
                )
                meta["session_candidate"] = None

    def snapshot_events(self, after_id: int) -> dict:
        with self.events_lock:
            events = [event.copy() for event in self.events if event["event_id"] > after_id]
            oldest = self.events[0]["event_id"] if self.events else 0
            latest = self.events[-1]["event_id"] if self.events else 0
        return {
            "stream_id": STREAM_ID,
            "oldest_event_id": oldest,
            "latest_event_id": latest,
            "events": events,
        }

    def _search_symbols(self, keyword: str) -> list:
        results = []
        if not keyword:
            return results

        # Match variety prefix
        for var, ex in VARIETY_TO_EXCHANGE.items():
            name = VARIETY_NAMES.get(var, var)
            if var.startswith(keyword) or keyword in var or keyword in name:
                results.append({
                    "code": f"{var}0",
                    "name": f"{name}主连",
                    "variety": name,
                    "exchange": ex,
                    "node": f"{var}0",
                })
        return results

    def exec_cmd(self, cmd: str, args: dict, timeout: float = 15.0):
        if not self.connected or not self.running:
            raise RuntimeError("TqApi is not connected")
        request_id = next(self.command_ids)
        resp_q = queue.Queue(maxsize=1)
        cancelled = threading.Event()
        queued_at = time.monotonic()
        expires_at = queued_at + timeout
        try:
            self.cmd_queue.put(
                (request_id, cmd, args, resp_q, queued_at, expires_at, cancelled),
                timeout=min(timeout, 0.25),
            )
        except queue.Full as exc:
            raise BridgeQueueFull(
                f"command queue full: id={request_id} cmd={cmd} size={self.cmd_queue.qsize()}"
            ) from exc

        try:
            ok, res = resp_q.get(timeout=timeout)
        except queue.Empty as exc:
            cancelled.set()
            symbol = args.get("tq_symbol") or ",".join(args.get("tq_symbols", [])[:3])
            raise BridgeCommandTimeout(
                f"command timed out after {timeout:.1f}s: id={request_id} cmd={cmd} "
                f"symbol={symbol or '-'} queue={self.cmd_queue.qsize()}"
            ) from exc
        if not ok:
            raise RuntimeError(res)
        return res


# Historical HTTP requests use a separate TqApi session. TqSdk retains kline
# serials for the lifetime of an API object, so deleting a dict entry does not
# release their subscriptions or memory from the live quote session.
def contract_transitions(table, main, day):
    history = [(str(d)[:10], str(c)) for d, c in zip(table["date"], table[main]) if str(d)[:10] <= day]
    return [(d + " 18:00:00", prev.split(".")[-1], nxt.split(".")[-1])
                   for (d, prev), (_, nxt) in zip(history, history[1:])
                   if prev != nxt and all(re.fullmatch(re.escape(main[5:]) + r"\d{3,4}", name)
                                          for name in (prev, nxt))]


def contract_segment(table, main, actual, last_start):
    """Tq dates are trading days. The previous trading day's night opens the segment."""
    rows = [(str(day)[:10], str(code)) for day, code in zip(table["date"], table[main])]
    eligible = [(day, code) for day, code in rows if day <= last_start[:10]]
    after_midnight = (last_start[11:16] < "04:00" and
                      (not eligible or eligible[-1][0] != last_start[:10]))
    if last_start[11:16] >= "18:00" or after_midnight:
        eligible += [(day, code) for day, code in rows if day > last_start[:10]][:1]
    if not eligible or eligible[-1][1] != actual:
        raise ValueError("current contract and trading-day history disagree")
    i = len(eligible) - 1
    while i and eligible[i - 1][1] == actual:
        i -= 1
    if not i or not re.fullmatch(re.escape(main[5:]) + r"\d{3,4}", eligible[i-1][1]):
        raise ValueError("unconfirmed start of main contract")
    return eligible[i][0], eligible[i - 1][0] + " 18:00:00"


def contract_minutes(frame, cutoff, historical=False):
    # Tq timestamps denote starts; storage uses Shanghai close times.
    frame = frame.loc[frame.id >= 0]
    if frame.empty:
        raise ValueError("empty actual contract")
    ends = pd.to_datetime(frame.datetime.astype("int64"), unit="ns") + pd.Timedelta(hours=8, minutes=1)
    closed = ends <= pd.Timestamp(cutoff)
    if historical:
        closed.iloc[-1] = False
    elif ends.iloc[-1] > pd.Timestamp(cutoff) - pd.Timedelta(seconds=30):
        closed.iloc[-1] = False
    frame = frame.loc[closed]
    if frame.empty or not (frame.id.diff().dropna() == 1).all():
        raise ValueError("missing actual minutes")
    return [[int(r.id), t, float(r.open), float(r.high), float(r.low), float(r.close),
             float(r.volume), float(r.close_oi)]
            for t, r in zip(ends.loc[closed].dt.strftime("%Y-%m-%d %H:%M:%S"), frame.itertuples())]


def actual_history(worker, args):
    main = args["main"]
    if worker.api is None:
        worker._open()
    api = worker.api
    actual = str(api.get_quote(main).underlying_symbol)
    if not re.fullmatch(re.escape(main[5:]) + r"\d{3,4}", actual):
        raise ValueError("unresolved actual contract")
    q = api.get_quote(actual)
    tick = float(q.price_tick)
    delivery = int(q.delivery_year) * 100 + int(q.delivery_month)
    if not 0 < tick < 1e6 or delivery < 200001 or not 1 <= delivery % 100 <= 12:
        raise ValueError("invalid actual contract metadata")
    now = datetime.datetime.now(datetime.timezone(datetime.timedelta(hours=8))).replace(tzinfo=None)
    key = (main, actual, now.date(), now.hour >= 18)
    cache = getattr(worker, "_mapping", {})
    if key not in cache:
        if len(cache) > 256:
            cache.clear()
        cache[key] = api.query_his_cont_quotes([main], n=400)
        worker._mapping = cache
    table = cache[key]
    before = args.get("before")
    if before and args.get("contract") == actual:
        # A separate historical clock pages past the 10,000 row live window.
        from tqsdk import TqBacktest, TqSim
        start = datetime.datetime.fromisoformat(before)
        # Anchor after the requested close, including when the close ends a session.
        # A later clock cannot leak into the page: contract_minutes clips by start.
        anchor = start + datetime.timedelta(hours=24)
        with TqApi(TqSim(), auth=TqAuth(worker.account, worker.password),
                   backtest=TqBacktest(start_dt=anchor, end_dt=anchor+datetime.timedelta(days=14)),
                   web_gui=False, disable_print=True) as history:
            frame = history.get_kline_serial(actual, 60, data_length=9900)
            rows = contract_minutes(frame, start, True)
        worker.last_used_at = time.monotonic()
        if rows[-1][1] != before:
            raise ValueError("historical minute anchor missing")
        return dict(contract=actual, delivery=delivery, tick=tick, day="", boundary="", rows=rows)
    tail = args.get("contract") == actual and args.get("tail")
    frame = worker._fetch(actual, 60, 9900)
    rows = contract_minutes(frame.tail(120) if tail else frame, now)
    last = (datetime.datetime.fromisoformat(rows[-1][1])-datetime.timedelta(minutes=1)).isoformat(" ")
    try:
        day, boundary = contract_segment(table, main, actual, last)
    except ValueError:
        cache.pop(key, None)
        raise
    if str(worker.api.get_quote(main).underlying_symbol) != actual:
        raise ValueError("main contract changed during synchronization")
    return dict(contract=actual, delivery=delivery, tick=tick, day=day, boundary=boundary, rows=rows,
                transitions=contract_transitions(table, main, day),
                multiple=int(q.volume_multiple) if pd.notna(getattr(q, "volume_multiple", None)) else 0)


async def handle_actual(request):
    symbol = request.query.get("symbol", "")
    if not history_worker or not re.fullmatch(r"[A-Za-z]{1,4}0", symbol):
        return web.json_response({"error":"invalid or unavailable symbol"}, status=400)
    main = SymbolMapper.parse_code(symbol)[2]
    if not main.startswith("KQ.m@") or main.split(".")[-1].upper() != symbol[:-1].upper():
        return web.json_response({"error":"unknown variety"}, status=400)
    try:
        args = dict(main=main, contract=request.query.get("contract"),
                    before=request.query.get("before"), tail=request.query.get("tail")=="1")
        result = await asyncio.to_thread(history_worker.fetch, args, 35.0)
        return web.json_response(result)
    except Exception as error:
        logger.warning("Actual history %s unavailable: %s", symbol, type(error).__name__)
        return web.json_response({"error":"actual history unavailable"}, status=503)


class TqHistoryWorker:
    # Rotating the TqApi session closes it and clears every cached kline serial,
    # so the next request for each key has to re-subscribe (~2s each). The
    # periodic 27-symbol refresh alone holds 27 keys and chart clients add one
    # per (symbol, period), which made 32 rotate constantly: 33 rotations in one
    # day turned a ~6s refresh round into 66s. Keep enough headroom that only a
    # genuinely large working set rotates the session; a cached serial is ~100KB,
    # so the larger cap costs only a few MB.
    MAX_SESSION_KEYS = 128
    IDLE_CLOSE_SECS = 3600.0

    def __init__(self, account: str, password: str):
        self.account = account
        self.password = password
        self.running = False
        self.thread: Optional[threading.Thread] = None
        self.api: Optional[TqApi] = None
        self.klines = {}
        self.queue = queue.Queue(maxsize=32)
        self.last_used_at = 0.0
        self.connected = False
        self.rotations = 0
        self.last_error: Optional[str] = None

    def start(self):
        self.running = True
        self.thread = threading.Thread(target=self._run, daemon=True, name="tq-history")
        self.thread.start()

    def stop(self):
        self.running = False
        try:
            self.queue.put_nowait(None)
        except queue.Full:
            pass
        if self.thread:
            self.thread.join(timeout=3.0)
        # TqApi is owned by the worker thread; _run closes it before exiting.
        # Never race a still-running wait_update from the HTTP/main thread.

    def _close(self):
        api = self.api
        self.api = None
        self.connected = False
        self.klines.clear()
        if api:
            try:
                api.close()
            except Exception as error:
                logger.debug("Historical TqApi close failed: %s", error)

    def _open(self):
        self._close()
        self.api = TqApi(auth=TqAuth(self.account, self.password))
        self.connected = True
        self.last_error = None

    def _fetch(self, tq_symbol: str, duration: int, data_length: int, *, http_tail=False):
        key = (tq_symbol, duration)
        idle = self.last_used_at and time.monotonic() - self.last_used_at >= self.IDLE_CLOSE_SECS
        if self.api is None or idle or (key not in self.klines and len(self.klines) >= self.MAX_SESSION_KEYS):
            if self.api is not None:
                self.rotations += 1
            self._open()
        requested = max(data_length, 1000)
        serial = self.klines.get(key)
        if serial is None or len(serial) < data_length:
            serial = self.api.get_kline_serial(
                tq_symbol, duration_seconds=duration, data_length=requested
            )
            self.klines[key] = serial
        deadline = time.time() + 12.0
        pumped = False
        while time.time() < deadline:
            if len(serial) > 0 and not pd.isna(serial.iloc[-1]["close"]):
                break
            self.api.wait_update(deadline=min(deadline, time.time() + 0.2))
            pumped = True
        if not pumped:
            # Cached serials already have a non-NaN last close; drain pending updates
            # so TqSdk applies any new ticks/bars before returning a snapshot.
            drain_deadline = time.time() + 0.05
            while time.time() < drain_deadline:
                if not self.api.wait_update(deadline=min(drain_deadline, time.time() + 0.02)):
                    break
        self.last_used_at = time.monotonic()
        return _copy_http_klines(serial, data_length) if http_tail else serial.copy()

    def _run(self):
        while self.running:
            wait_timeout = 0.05 if self.api is not None else 1.0
            try:
                request = self.queue.get(timeout=wait_timeout)
            except queue.Empty:
                if self.api is not None:
                    if self.last_used_at and (
                        time.monotonic() - self.last_used_at >= self.IDLE_CLOSE_SECS
                    ):
                        self.rotations += 1
                        self._close()
                    else:
                        try:
                            self.api.wait_update(deadline=time.time() + 0.05)
                        except Exception as error:
                            self.last_error = f"{type(error).__name__}: {str(error)[:500]}"
                            logger.warning("Historical TqApi idle pump failed: %s", self.last_error)
                            self._close()
                continue
            if request is None:
                break
            args, response, cancelled = request
            if cancelled.is_set():
                continue
            try:
                result = actual_history(self, args) if "main" in args else self._fetch(
                    args["tq_symbol"], args["duration_seconds"], args["data_length"],
                    http_tail=args.get("http_tail", False),
                )
                if not cancelled.is_set():
                    response.put_nowait((True, result))
            except Exception as error:
                self.last_error = f"{type(error).__name__}: {str(error)[:500]}"
                logger.warning("Historical TqApi request failed: %s", self.last_error)
                # A mapping mismatch is local to a variety. Do not discard all
                # active subscriptions when Tq is between trading days.
                if "main" not in args or not isinstance(error, ValueError):
                    self._close()
                if not cancelled.is_set():
                    response.put_nowait((False, self.last_error))
        self._close()

    def fetch(self, args: dict, timeout: float = 15.0):
        if not self.running:
            raise RuntimeError("historical TqApi worker is not running")
        response = queue.Queue(maxsize=1)
        cancelled = threading.Event()
        try:
            self.queue.put((args, response, cancelled), timeout=min(timeout, 0.25))
        except queue.Full as exc:
            raise BridgeQueueFull("historical TqApi queue is full") from exc
        try:
            ok, result = response.get(timeout=timeout)
        except queue.Empty as exc:
            cancelled.set()
            raise BridgeCommandTimeout(
                f"historical kline command timed out after {timeout:.1f}s"
            ) from exc
        if not ok:
            raise RuntimeError(result)
        return result


# Global worker instances
worker: Optional[TqDataWorker] = None
history_worker: Optional[TqHistoryWorker] = None


async def handle_health(request: web.Request) -> web.Response:
    global worker, history_worker
    if not worker or not worker.running:
        return web.json_response({
            "service": SERVICE_NAME,
            "pid": os.getpid(),
            "status": "error",
            "tq_connected": False,
            "fatal": False,
            "reason": "TianQin worker is not initialized or connected"
        }, status=503)

    if worker.reconnecting or worker.reconnect_requested.is_set():
        return web.json_response({
            "service": SERVICE_NAME,
            "pid": os.getpid(),
            "status": "reconnecting",
            "tq_connected": False,
            "worker_alive": bool(worker.thread and worker.thread.is_alive()),
            "reconnecting": True,
            "last_transport_error": worker.last_transport_error,
        }, status=503)

    if worker.startup_error:
        return web.json_response({
            "service": SERVICE_NAME,
            "pid": os.getpid(),
            "status": "error",
            "tq_connected": False,
            "reconnecting": False,
            "fatal": True,
            "reason": f"TqApi initialization failed: {worker.startup_error}"
        }, status=503)

    if not worker.connected:
        return web.json_response({
            "service": SERVICE_NAME,
            "pid": os.getpid(),
            "status": "starting",
            "tq_connected": False,
            "reconnecting": False,
            "fatal": False,
            "reason": "TqApi connection is still initializing"
        }, status=503)

    if not worker.thread or not worker.thread.is_alive():
        return web.json_response({
            "service": SERVICE_NAME,
            "pid": os.getpid(),
            "status": "error",
            "tq_connected": False,
            "reconnecting": False,
            "fatal": True,
            "reason": "TianQin worker thread is dead"
        }, status=503)

    # Worker 循环心跳与真实市场事件心跳必须分开判断。
    heartbeat_age = time.time() - worker.last_update_time
    if heartbeat_age > 4.0:
        return web.json_response({
            "service": SERVICE_NAME,
            "pid": os.getpid(),
            "status": "error",
            "tq_connected": False,
            "reconnecting": False,
            "reason": f"TianQin worker heartbeat timed out ({heartbeat_age:.1f}s ago)"
        }, status=503)

    # Perform active probe to verify command queue responsiveness
    try:
        ping_res = await asyncio.to_thread(worker.exec_cmd, "ping", {}, 1.0)
        if ping_res != "pong":
            return web.json_response({
                "service": SERVICE_NAME,
                "pid": os.getpid(),
                "status": "error",
                "tq_connected": False,
                "reconnecting": False,
                "reason": "Worker ping response mismatch"
            }, status=503)
    except Exception as e:
        return web.json_response({
            "service": SERVICE_NAME,
            "pid": os.getpid(),
            "status": "error",
            "tq_connected": False,
            "reconnecting": False,
            "reason": f"Worker unresponsive to ping: {e}"
        }, status=503)

    market_event_age = (
        time.time() - worker.last_market_event_at
        if worker.last_market_event_at > 0
        else None
    )
    market_expected = any(
        getattr(status, "trade_status", None) == "CONTINOUS"
        for status in worker.trading_statuses.values()
    )
    stale = market_expected and (
        market_event_age is None or market_event_age > MARKET_STALE_SECS
    )
    payload = {
        "service": SERVICE_NAME,
        "pid": os.getpid(),
        "started_at": SERVER_STARTED_AT,
        "stream_id": STREAM_ID,
        "status": "stale" if stale else "ok",
        "tq_connected": True,
        "reconnecting": False,
        "fatal": False,
        "worker_alive": True,
        "data_ready": bool(worker.quotes or worker.klines),
        "subscriptions": len(worker.subscription_specs),
        "quotes_cached": len(worker.quotes),
        "klines_cached": len(worker.klines),
        "persistent_klines_cached": len(worker.kline_meta),
        "transient_history_keys": len(history_worker.klines) if history_worker else 0,
        "transient_history_connected": bool(history_worker and history_worker.connected),
        "transient_history_rotations": history_worker.rotations if history_worker else 0,
        "transient_history_queue": history_worker.queue.qsize() if history_worker else 0,
        "transient_history_error": history_worker.last_error if history_worker else None,
        "queue_size": worker.cmd_queue.qsize(),
        "heartbeat_age": round(heartbeat_age, 3),
        "last_wait_update_at": datetime.datetime.fromtimestamp(
            worker.last_update_time, tz=datetime.timezone.utc
        ).isoformat(),
        "last_market_event_at": (
            datetime.datetime.fromtimestamp(
                worker.last_market_event_at, tz=datetime.timezone.utc
            ).isoformat()
            if worker.last_market_event_at > 0 else None
        ),
        "event_lag_ms": int(market_event_age * 1000) if market_event_age is not None else None,
        "stale": stale,
        "server_time": datetime.datetime.now().strftime("%Y-%m-%d %H:%M:%S"),
    }
    if stale:
        payload["reason"] = "TianQin market event stream is stale during continuous trading"
    return web.json_response(payload, status=503 if stale else 200)


async def handle_subscribe_klines(request: web.Request) -> web.Response:
    global worker
    if not worker or not worker.connected:
        return web.json_response({"error": "TianQin data service not connected"}, status=503)
    try:
        data = await request.json()
    except Exception:
        data = {}
    symbols = data.get("symbols", [])
    period = str(data.get("period", "5m")).lower()
    data_length = min(max(int(data.get("data_length", 1000)), 10), 8000)
    duration_map = {"1m": 60, "5m": 300, "15m": 900, "30m": 1800, "60m": 3600}
    duration = duration_map.get(period)
    if not symbols or duration is None:
        return web.json_response({"error": "symbols and a supported period are required"}, status=400)
    subscriptions = []
    pre_failed: list[str] = []
    for symbol in symbols:
        exchange, _, tq_symbol = SymbolMapper.parse_code(str(symbol))
        if not exchange:
            logger.warning("Skip unknown symbol mapping: %s", symbol)
            pre_failed.append(str(symbol).upper())
            continue
        subscriptions.append({
            "symbol": str(symbol).upper(),
            "tq_symbol": tq_symbol,
            "period": period,
            "duration_seconds": duration,
        })
    if not subscriptions:
        return web.json_response(
            {"error": f"no valid symbol mapping: {pre_failed}", "failed": pre_failed},
            status=400,
        )
    try:
        # 冷启动 22 品种需更长超时，按品种数自适应（与 Rust 客户端保持一致）
        adaptive_timeout = max(18.0, min(35.0, 15.0 + len(subscriptions)))
        result = await asyncio.to_thread(
            worker.exec_cmd,
            "subscribe_klines",
            {"subscriptions": subscriptions, "data_length": data_length},
            adaptive_timeout,
        )
        # 合并预检失败的映射与 worker 内失败
        if pre_failed:
            existing_failed = result.get("failed") or []
            result["failed"] = existing_failed + pre_failed
        return web.json_response(result)
    except Exception as e:
        status = 504 if isinstance(e, BridgeCommandTimeout) else 503
        return web.json_response({"error": f"{type(e).__name__}: {e}"}, status=status)


async def handle_events(request: web.Request) -> web.Response:
    global worker
    if not worker or not worker.connected:
        return web.json_response({"error": "TianQin data service not connected"}, status=503)
    try:
        after_id = max(0, int(request.query.get("after_id", "0")))
        timeout = min(max(float(request.query.get("timeout", "25")), 0.0), 25.0)
    except ValueError:
        return web.json_response({"error": "invalid after_id or timeout"}, status=400)
    deadline = time.monotonic() + timeout
    while True:
        snapshot = worker.snapshot_events(after_id)
        if snapshot["events"] or time.monotonic() >= deadline:
            return web.json_response(snapshot)
        await asyncio.sleep(0.05)


def execution_quote(q, tq_symbol):
    def number(name):
        value = getattr(q, name, 0.0)
        return float(value) if value is not None and not pd.isna(value) and abs(float(value)) < 1e100 else 0.0
    return {"instrument_id": tq_symbol.split(".")[-1],
            "exchange_id": str(getattr(q, "exchange_id", "") or ""),
            "underlying_symbol": str(getattr(q, "underlying_symbol", "") or ""),
            "latest": number("last_price"), "bid": number("bid_price1"), "ask": number("ask_price1"),
            "price_tick": number("price_tick"), "lower_limit": number("lower_limit"), "upper_limit": number("upper_limit"),
            "datetime": str(getattr(q, "datetime", "") or "")}


def requested_execution_event(event, mapping):
    aliases = [code for code in event.get("codes", [event["code"]]) if code in mapping]
    if not aliases:
        actual = event["quote"]["underlying_symbol"]
        aliases = [code for code, symbol in mapping.items() if actual and symbol == actual]
    if not aliases:
        return None
    # Keep the requested main alias for strategy context, while actual-contract
    # subscribers in other instances can still route by quote.instrument_id.
    code = next((code for code in aliases if mapping[code].startswith("KQ.")), aliases[0])
    return {"id": event["id"], "code": code, "quote": event["quote"]}


async def handle_execution_events(request):
    if not worker or not worker.connected:
        return web.json_response({"error": "行情连接未就绪"}, status=503)
    data = await request.json()
    codes = [str(code).upper() for code in data.get("symbols", [])]
    mapping = {code: SymbolMapper.parse_code(code)[2] for code in codes}
    try:
        await asyncio.to_thread(worker.exec_cmd, "subscribe_execution", {"mapping": mapping}, 5.0)
    except Exception as exc:
        return web.json_response({"error": str(exc)}, status=503)
    after = int(data.get("after_id", 0))
    requested_stream_id = data.get("stream_id")
    deadline = time.monotonic() + min(25.0, float(data.get("wait_seconds", 20)))
    while True:
        if not worker.connected:
            return web.json_response({"error": "行情连接中断"}, status=503)
        with worker.events_lock:
            if not worker.connected:
                return web.json_response({"error": "行情连接中断"}, status=503)
            stream_id = worker.execution_stream_id
            reset = requested_stream_id != stream_id
            oldest = worker.execution_events[0]["id"] if worker.execution_events else 0
            gap = not reset and after > 0 and oldest > after + 1
            source = [event for event in worker.execution_events if event["id"] > after]
            if reset:
                source = [{"id": worker.execution_seq, **entry} for entry in worker.execution_books.values()]
            events = [selected for event in source
                      if (selected := requested_execution_event(event, mapping)) is not None]
            latest = worker.execution_seq
        if events or reset or gap or time.monotonic() >= deadline:
            return web.json_response({"stream_id": stream_id, "latest_event_id": latest, "gap": gap, "events": events})
        if not worker.connected:
            return web.json_response({"error": "行情连接中断"}, status=503)
        await asyncio.sleep(0.02)


async def handle_quotes(request: web.Request) -> web.Response:
    global worker
    if not worker or not worker.connected:
        return web.json_response({"error": "TianQin data service not connected"}, status=503)

    try:
        data = await request.json()
    except Exception:
        data = {}

    symbols = data.get("symbols", [])
    if isinstance(symbols, str):
        symbols = [symbols]

    if not symbols:
        return web.json_response({"quotes": {}})

    # Map all symbols to TqSdk symbols
    mapping = {}
    for code in symbols:
        _, _, tq_sym = SymbolMapper.parse_code(code)
        mapping[code] = tq_sym

    tq_symbols = list(set(mapping.values()))
    try:
        quotes_dict = await asyncio.to_thread(
            worker.exec_cmd, "subscribe_quotes", {"tq_symbols": tq_symbols}, 18.0
        )
    except Exception as e:
        logger.warning("Error subscribing quotes for %s: %s", symbols, e)
        status = 504 if isinstance(e, BridgeCommandTimeout) else 503
        return web.json_response({"error": f"{type(e).__name__}: {e}"}, status=status)

    out = {}
    for code, tq_sym in mapping.items():
        q = quotes_dict.get(tq_sym)
        if q is None or pd.isna(q.last_price):
            continue

        pre_settle = q.pre_settlement if not pd.isna(q.pre_settlement) and q.pre_settlement > 0 else q.pre_close
        if pd.isna(pre_settle):
            pre_settle = 0.0

        change_pct = None
        if pre_settle > 0.0:
            change_pct = round((q.last_price - pre_settle) / pre_settle * 100.0, 4)

        _, var, _ = SymbolMapper.parse_code(code)
        name = VARIETY_NAMES.get(var, var)
        if code.endswith("0"):
            name = f"{name}主连"

        out[code] = {
            "code": code,
            "name": name,
            "latest": float(q.last_price),
            "prev_settle": float(pre_settle),
            "change_pct": change_pct,
            "volume": float(q.volume) if not pd.isna(q.volume) else 0.0,
            "hold": float(q.open_interest) if not pd.isna(q.open_interest) else 0.0,
            "high": float(q.highest) if not pd.isna(q.highest) else float(q.last_price),
            "low": float(q.lowest) if not pd.isna(q.lowest) else float(q.last_price),
            "open": float(q.open) if not pd.isna(q.open) else float(q.last_price),
            "datetime": str(q.datetime) if hasattr(q, "datetime") else "",
            "instrument_id": tq_sym.split(".")[-1],
            "exchange_id": str(getattr(q, "exchange_id", "") or ""),
            "underlying_symbol": str(getattr(q, "underlying_symbol", "") or ""),
            "bid": float(q.bid_price1) if not pd.isna(q.bid_price1) else 0.0,
            "ask": float(q.ask_price1) if not pd.isna(q.ask_price1) else 0.0,
            "price_tick": float(q.price_tick) if not pd.isna(q.price_tick) else 0.0,
            "lower_limit": float(q.lower_limit) if not pd.isna(q.lower_limit) else 0.0,
            "upper_limit": float(q.upper_limit) if not pd.isna(q.upper_limit) else 0.0,
        }

    return web.json_response({"quotes": out})


async def handle_kline(request: web.Request) -> web.Response:
    global worker, history_worker
    if not worker or not worker.connected:
        return web.json_response({"error": "TianQin data service not connected"}, status=503)

    symbol = request.query.get("symbol", "").strip()
    if not symbol:
        return web.json_response({"error": "Missing symbol parameter"}, status=400)

    period = request.query.get("period", "5m").strip().lower()
    count = int(request.query.get("count", "300"))
    count = min(max(count, 1), 8000)

    # Convert period to duration in seconds
    duration_map = {
        "1m": 60, "1": 60,
        "5m": 300, "5": 300,
        "15m": 900, "15": 900,
        "30m": 1800, "30": 1800,
        "60m": 3600, "60": 3600, "1h": 3600,
        "120m": 7200, "2h": 7200,
        "240m": 14400, "4h": 14400,
        "1d": 86400, "d": 86400, "day": 86400,
    }
    duration_secs = duration_map.get(period, 300)

    _, _, tq_symbol = SymbolMapper.parse_code(symbol)

    klines_df = None
    if worker.connected and (tq_symbol, duration_secs) in worker.klines:
        try:
            klines_df = await asyncio.to_thread(
                worker.exec_cmd,
                "get_cached_kline",
                {"tq_symbol": tq_symbol, "duration_seconds": duration_secs, "data_length": count},
                2.0,
            )
        except Exception:
            klines_df = None

    if klines_df is None:
        try:
            if not history_worker:
                raise RuntimeError("historical TqApi worker is unavailable")
            klines_df = await asyncio.to_thread(
                history_worker.fetch,
                {"tq_symbol": tq_symbol, "duration_seconds": duration_secs, "data_length": count, "http_tail": True},
                15.0,
            )
        except Exception as e:
            logger.warning("Error fetching K-lines for %s (%s): %s", symbol, tq_symbol, e)
            status = 504 if isinstance(e, BridgeCommandTimeout) else 503
            return web.json_response({"error": f"{type(e).__name__}: {e}"}, status=status)
    if klines_df is None or len(klines_df) == 0:
        return web.json_response({"symbol": symbol, "period": period, "klines": []})

    # Convert K-lines to standard format
    # Note: Align timestamp to Bar END TIME by adding duration_seconds to start time!
    rows = []

    quote = worker.quotes.get(tq_symbol)
    last_price = getattr(quote, "last_price", None) if quote is not None else None
    if last_price is not None and not pd.isna(last_price):
        try:
            last_price = float(last_price)
        except (ValueError, TypeError):
            last_price = None
    else:
        last_price = None

    # If the last bar has NaN close (e.g. unclosed bar before any trade in this bar),
    # fill with last_price from quote so it is not dropped by dropna
    if len(klines_df) > 0 and last_price is not None:
        last_idx = klines_df.index[-1]
        if pd.isna(klines_df.at[last_idx, "close"]):
            if pd.isna(klines_df.at[last_idx, "open"]):
                klines_df.at[last_idx, "open"] = last_price
            if pd.isna(klines_df.at[last_idx, "high"]):
                klines_df.at[last_idx, "high"] = max(klines_df.at[last_idx, "open"], last_price)
            if pd.isna(klines_df.at[last_idx, "low"]):
                klines_df.at[last_idx, "low"] = min(klines_df.at[last_idx, "open"], last_price)
            klines_df.at[last_idx, "close"] = last_price
            if pd.isna(klines_df.at[last_idx, "volume"]):
                klines_df.at[last_idx, "volume"] = 0.0

    # Drop rows with NaN close
    valid_df = klines_df.dropna(subset=["close"]).tail(count)

    for _, row in valid_df.iterrows():
        # datetime in TqSdk is nanoseconds epoch UTC
        ts_nano = row["datetime"]
        ts_sec = ts_nano / 1e9
        # Add duration_secs to convert from Bar Start Time to Bar End Time (matching Sina convention)
        dt_end = datetime.datetime.fromtimestamp(ts_sec + duration_secs + 28800, tz=datetime.timezone.utc)
        dt_str = dt_end.strftime("%Y-%m-%d %H:%M:%S")

        hold_val = row.get("close_oi", row.get("open_oi", 0.0))
        if pd.isna(hold_val):
            hold_val = 0.0

        rows.append({
            "datetime": dt_str,
            "open": float(row["open"]),
            "high": float(row["high"]),
            "low": float(row["low"]),
            "close": float(row["close"]),
            "volume": float(row["volume"]),
            "hold": float(hold_val),
        })

    quote = worker.quotes.get(tq_symbol)
    underlying_symbol = getattr(quote, "underlying_symbol", None) if quote is not None else None
    logger.info(
        "KLINE_MAPPING symbol=%s tq_symbol=%s underlying_symbol=%s period=%s",
        symbol, tq_symbol, underlying_symbol, period,
    )
    _trace_kline_sequence(
        "tqsdk_dataframe", symbol, tq_symbol, period, count, rows,
    )

    response_body = {
        "symbol": symbol,
        "period": period,
        "includes_current": True,
        "klines": rows,
    }
    _trace_kline_sequence(
        "bridge_http",
        symbol,
        tq_symbol,
        period,
        count,
        response_body["klines"],
        raw_text_len=None,
    )
    return web.json_response(response_body)


async def handle_trading_calendar(request: web.Request) -> web.Response:
    global worker
    if not worker or not worker.connected:
        return web.json_response({"error": "TqApi not connected"}, status=503)

    start_dt = request.query.get("start")
    end_dt = request.query.get("end")

    try:
        results = await asyncio.to_thread(
            worker.exec_cmd,
            "get_trading_calendar",
            {"start_dt": start_dt, "end_dt": end_dt},
            10.0,
        )
        return web.json_response({"calendar": results})
    except Exception as e:
        status = 504 if isinstance(e, BridgeCommandTimeout) else 503
        return web.json_response({"error": f"{type(e).__name__}: {e}"}, status=status)


async def handle_search(request: web.Request) -> web.Response:
    global worker
    keyword = request.query.get("keyword", "").strip()
    if not worker or not worker.connected:
        return web.json_response({"results": []})

    try:
        results = await asyncio.to_thread(
            worker.exec_cmd, "search", {"keyword": keyword}, 3.0
        )
        return web.json_response({"results": results})
    except Exception as e:
        status = 504 if isinstance(e, BridgeCommandTimeout) else 503
        return web.json_response({"error": f"{type(e).__name__}: {e}"}, status=status)


def create_app() -> web.Application:
    app = web.Application()
    app.router.add_get("/health", handle_health)
    app.router.add_post("/api/subscribe-klines", handle_subscribe_klines)
    app.router.add_get("/api/events", handle_events)
    app.router.add_post("/api/quotes", handle_quotes)
    app.router.add_post("/api/execution-events", handle_execution_events)
    app.router.add_get("/api/quotes", handle_quotes)
    app.router.add_get("/api/actual", handle_actual)
    app.router.add_get("/api/kline", handle_kline)
    app.router.add_get("/api/search", handle_search)
    app.router.add_get("/api/trading-calendar", handle_trading_calendar)
    return app


class _AccessAggregator:
    """把高频成功访问折叠成每分钟一行，异常仍逐条输出。

    逐条访问日志会淹没有用信息，但"每分钟多少次"恰恰是排查重连风暴的依据，
    因此折叠时保留 count / errors / avg_ms / max_ms，慢请求和风暴都还看得见。
    """

    def __init__(self, window_secs: float = 60.0):
        self.window_secs = window_secs
        self._lock = threading.Lock()
        self._buckets: Dict[str, Dict[str, float]] = {}
        self._started = time.time()
        self._flusher: Optional[threading.Thread] = None

    def observe(self, key: str, status: int, elapsed_ms: float) -> None:
        with self._lock:
            bucket = self._buckets.setdefault(
                key, {"count": 0.0, "errors": 0.0, "total_ms": 0.0, "max_ms": 0.0}
            )
            bucket["count"] += 1
            if status >= 400:
                bucket["errors"] += 1
            bucket["total_ms"] += elapsed_ms
            bucket["max_ms"] = max(bucket["max_ms"], elapsed_ms)
            start_flusher = self._flusher is None
            if start_flusher:
                self._flusher = threading.Thread(
                    target=self._run, name="tq-access-flush", daemon=True
                )
        if start_flusher:
            self._flusher.start()

    def _run(self) -> None:
        while True:
            time.sleep(self.window_secs)
            self.flush()

    def flush(self, now: Optional[float] = None) -> None:
        now = time.time() if now is None else now
        with self._lock:
            if now - self._started < self.window_secs:
                return
            buckets, self._buckets = self._buckets, {}
            self._started = now
        for key, bucket in sorted(buckets.items()):
            count = int(bucket["count"])
            logger.info(
                "HTTP_SUMMARY %s count=%d errors=%d avg_ms=%.1f max_ms=%.0f",
                key,
                count,
                int(bucket["errors"]),
                bucket["total_ms"] / count,
                bucket["max_ms"],
            )


ACCESS_AGGREGATE = _AccessAggregator()


class AggregatingAccessLogger(AccessLogger):
    """探活静默、高频访问按分钟汇总，任何 4xx/5xx 逐条保留。"""

    SILENT_PATHS = frozenset({"/health", "/api/events"})

    def log(self, request, response, elapsed):
        path = request.path
        status = response.status
        if status >= 400:
            logger.warning(
                "HTTP %s %s -> %s (%.0fms)",
                request.method,
                path,
                status,
                elapsed * 1000,
            )
            return
        if path in self.SILENT_PATHS:
            return
        if logger.isEnabledFor(logging.DEBUG):
            # 现场复现时保留原始逐条访问日志，排查结束后重启即恢复聚合。
            super().log(request, response, elapsed)
            return
        ACCESS_AGGREGATE.observe(f"{request.method} {path}", status, elapsed * 1000)


def main():
    global worker, history_worker
    parser = argparse.ArgumentParser(description="TqSdk Bridge for N-Trend")
    parser.add_argument("--port", type=int, default=8765, help="HTTP port to listen on")
    parser.add_argument("--parent-pid", type=int, default=0, help="Parent ntrend process PID")
    parser.add_argument("--account", type=str, default="", help="ShinnyTech account")
    parser.add_argument("--password", type=str, default="", help="ShinnyTech password")
    args = parser.parse_args()

    account = os.environ.get("TQ_ACCOUNT", args.account)
    password = os.environ.get("TQ_PASSWORD", args.password)
    port = int(os.environ.get("TQ_PORT", args.port))

    if args.parent_pid > 0:
        def parent_is_alive(parent_pid: int) -> bool:
            if os.name == "nt":
                # Windows 的 os.kill(pid, 0) 会调用 TerminateProcess，不能用于探活。
                # 用只读的进程同步句柄判断是否已经退出。
                import ctypes
                from ctypes import wintypes
                synchronize = 0x00100000
                wait_timeout = 0x00000102
                kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
                kernel32.OpenProcess.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
                kernel32.OpenProcess.restype = wintypes.HANDLE
                kernel32.WaitForSingleObject.argtypes = (wintypes.HANDLE, wintypes.DWORD)
                kernel32.WaitForSingleObject.restype = wintypes.DWORD
                kernel32.CloseHandle.argtypes = (wintypes.HANDLE,)
                kernel32.CloseHandle.restype = wintypes.BOOL
                handle = kernel32.OpenProcess(synchronize, False, parent_pid)
                if not handle:
                    return False
                try:
                    return kernel32.WaitForSingleObject(handle, 0) == wait_timeout
                finally:
                    kernel32.CloseHandle(handle)
            try:
                os.kill(parent_pid, 0)
                return True
            except OSError:
                return False

        def watch_parent(parent_pid: int):
            while True:
                time.sleep(2.0)
                if not parent_is_alive(parent_pid):
                    logger.warning("Parent process %d exited; terminating bridge", parent_pid)
                    os._exit(0)

        threading.Thread(target=watch_parent, args=(args.parent_pid,), daemon=True).start()

    logger.info("Initializing TqBridge on 127.0.0.1:%d ...", port)
    worker = TqDataWorker(account=account, password=password)
    worker.start()
    history_worker = TqHistoryWorker(account=account, password=password)
    history_worker.start()

    app = create_app()
    try:
        web.run_app(
            app,
            host="127.0.0.1",
            port=port,
            print=logger.info,
            access_log_class=AggregatingAccessLogger,
        )
    except OSError as e:
        logger.error("Port %d is already in use: %s", port, e)
    finally:
        if worker:
            worker.stop()
        if history_worker:
            history_worker.stop()


if __name__ == "__main__":
    main()
