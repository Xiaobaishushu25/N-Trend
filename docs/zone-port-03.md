# 关键区域原生 Rust 分析 · PORT-03

2026-12-30，T1.8.2-eng.3。工程父版 [PORT-02](zone-port-02.md) / 14f201a，父版归档 SHA-256 为 `487f53f6fa8653f620939394be4d786f655205a4f2b8d6736f9739a09cf2b1cd`。研究主版仍为 T1.8.1 / MERGE-06，A 未冻结。沿用既有 15m 收线、同合约和观察口径。没有新增交易、回测或部署。

## 运行与升级

服务器的关键区域扫描、识别、反应和候选判断全部在 n-core 内执行。无需 Node、Python、JS 引擎或研究目录。删除了子进程、进程间通信、整批候选 JSON 和三个管道线程。沿用公共 StrategyAnalyzer、行情快照、计算许可、单消费者和独立短事务。原有 Vue 客户端构建和离线 JS 参考对照仍各自使用 Node。

- [入口](../crates/n-core/src/analyze/zone/mod.rs)每次只传入已收线前缀，逐根消费候选。单批最多 128 帧，首次额外预热 459 根。保留每段 16,384 根、单根 4,096 tick、未压缩检查点和输出各 8 MiB 的限制。原有子进程的内存和超时设置随子进程移除。
- [扫描](../crates/n-core/src/analyze/zone/scanner.rs)与[选区](../crates/n-core/src/analyze/zone/selection.rs)共用整数 tick 振幅窗口。选区保存证据、锁定边界、身份、弱化和角色变更，Q1 资格独立于当前槽位。
- [逐根状态](../crates/n-core/src/analyze/zone/native.rs)保存主区变化点、上一帧障碍和当前访问记录。[反应](../crates/n-core/src/analyze/zone/reaction.rs)使用上一根已公布的区域和本根收线，重叠新主框可否决原突破。RE1 单根分支只在要求诊断时计算，不推进实际访问记录。[过滤](../crates/n-core/src/analyze/zone/filters.rs)在主判排序后计算 D-S1，并独立检测 R-C5。
- 状态格式发生变化，分析版本升级为 T1.8.2-eng.3。首次启动旧版检查点按品种失效，按当前同合约历史重新预热。旧版本结果不在新版接口展示，首批成功后游标与事件在一个事务中替换。升级期间监控可能暂时显示排队或补算。N 字形游标不受影响。回退至 14f201a 也会触发关键区域重建，且旧版本仍需 Node。

## 核验边界

仅复用已开放的 H05-01 输入、原候选第三列及合成线。按 scripts/zone_sources.json 核对 34 份归档源码和另列 8 份上游文件。离线探针编译与服务器相同的 Rust 源文件，每 73 根序列化和恢复。脚本用原版研究代码校验旧适配层，再逐根对照 Rust 版对外输出。脚本位于 scripts/zone_reference 的旧实现不参与服务器编译。

120 个同合约段、67,208 帧的候选、主区、障碍、变化、主判及事件均一致，共 5,409 条事件。额外比对 40,624 个次级判断和 10 个 RE1 分支的排序、区域、状态、原因、访问、有效标签、参考价和阻断状态。常规候选 764，独立 R-C5 候选 10。D-S1 判断 761 次，通过 216 次，含高质量 41 次。这些数字仅作兼容性核对。

## 复现

H 盘工作树根目录下执行。常规测试直接运行原生恢复和数据库事务用例。额外采样脚本只在测试机使用 Python 与 psutil。最后一条命令仅在获准访问对应已开放输入时使用。

```powershell
$env:CARGO_TARGET_DIR = Join-Path $PWD 'target'
$env:TEMP = Join-Path $env:CARGO_TARGET_DIR 'temp'
$env:TMP = $env:TEMP
New-Item -ItemType Directory -Force $env:TEMP | Out-Null
cargo test --offline --locked -j 4 -p n-core -p n-headless -p n-protocol --lib --bin n-headless -- --test-threads=3
$core = (Get-ChildItem target/debug/deps/n_core-*.exe | Sort-Object LastWriteTime -Descending | Select-Object -First 1).FullName
$python = (Get-Command python).Source
$old = $env:PATH
try {
  $env:PATH = "$env:SystemRoot\System32;$env:SystemRoot"
  if (Get-Command node -ErrorAction SilentlyContinue) { throw 'Unexpected Node' }
  & $core zone_ --include-ignored --test-threads=1 --nocapture
  & $python scripts/profile_zone_load.py $core
} finally {
  $env:PATH = $old
}
./scripts/check_zone_port.ps1 ../..
```

## 本机结果

常规回归 926 项通过，7 项默认忽略。PATH 仅保留 Windows 系统目录并确认找不到 node 后，关键区域专项 7 项通过，含 6 项常规用例及 1 项负载测试。覆盖 D-S1 恰好 20% 与双向镜像、新主区重叠否决、旧版检查点重建前后结果和事件一致、重启、修订、换月、写入回滚与监控状态。

沿用 PORT-02 的 22 品种合成测试、数据库和并发口径。最终两次运行的 600 根冷启动总耗时分别为 7.307 秒和 7.851 秒，第一次增量为 166 和 164 毫秒，第二次为 90 和 88 毫秒。前版记录为 1.78–1.84 秒每次增量。两次均全部追平，无重复提交或写入错误。冷启动组合读 P95 为 11.80 和 17.54 毫秒，竞争写 P95 为 0.408 和 0.500 毫秒，最长写入 16.06 毫秒。增量阶段耗时短，每轮仅 2–4 次竞争写入，不据此推断尾延迟。

独立采样进程 RSS 峰值 31,780,864 字节，约 30.3 MiB，子进程数为 0。末轮全部压缩检查点合计 23,364 字节。每轮前后 WAL 文件均为 4,297,192 字节。调试构建、合成行情、隔离临时库，未覆盖生产服务器长期运行、网络和交易延迟。
