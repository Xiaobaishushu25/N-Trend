# 多策略重构首批基线

起点为 `codex/signal-quality-v1` 的 `0120c7cf59d7d64d6c818da23bd42684131f821a`。新工作树位于主目录下的 `.worktrees/multi-strategy`，分支为 `codex/multi-strategy`。原有前端改动与本地研究文档独立保留。

## 研究边界

- [代码清单](../scripts/zone_sources.json) 固定 T1.8.1 / MERGE-06 的原清单及 34 份归档源码。另列的 8 份上游代码仅能证明本次准备时读取的版本，不能证明与历史运行时相同。A 尚未冻结。
- [校验工具](../scripts/verify_zone_sources.py) 只读取并校验上述文件，可生成独占创建的本地 ZIP。归档包含两份清单和 42 份源码，存放于新工作树的 `target/zone-reference.zip`，不随 Git 分发，清理 target 前请保留副本。生产代码不依赖此归档。
- 本批仅改公共计算和扫描边界。没有执行课题二研究脚本、读取封存行情、检验收益或改变交易规则。后续修改策略前重新核对研究指导思想、规则变更指南和版本台账。

## 已接入的公共边界

| 位置 | 约定 |
| --- | --- |
| [common.rs](../crates/n-core/src/analyze/common.rs) | 调用方提供同品种、同周期、按时间升序且已收线的快照。ClosedHistory 借用截至指定时刻的前缀，不补齐缺口。current_contract 依赖换月标志，仅供明确要求同合约的计算使用。 |
| [service/mod.rs](../crates/n-core/src/service/mod.rs) | R3 游标恢复和闭合事件按准确时间二分查找。游标缺失从头扫描，目标线缺失报错。保留历史指纹、已提交边界与水位认领逻辑。二分只加速定位，前缀指纹仍需线性扫描。 |
| [indicators.rs](../crates/n-core/src/analyze/indicators.rs) | ATR 共用真实波幅计算，换月当根忽略跨合约跳空，保留原有滚动窗口和加减顺序。输出仍为整段序列，临时 TR 最多保留一个周期。 |
| [scoring.rs](../crates/n-core/src/analyze/scoring.rs) 与 [manual_level.rs](../crates/n-core/src/analyze/manual_level.rs) | 复用上下影线公式，评分、阈值、触发规则留在原模块。 |

未增加数据库连接、写事务、后台任务或账户订阅。没有改订单、配置协议或数据库结构。回退本批代码无需迁移数据。

## 复核步骤

以下在新工作树执行。校验命令的相对路径指向原研究工作区。加上 `--snapshot target/新文件名.zip` 可另存归档。

```powershell
$env:CARGO_TARGET_DIR = Join-Path $PWD 'target'
$env:TEMP = Join-Path $env:CARGO_TARGET_DIR 'temp'
$env:TMP = $env:TEMP
New-Item -ItemType Directory -Force $env:TEMP | Out-Null
python scripts/verify_zone_sources.py ../..
cargo test --offline --locked -j 4 -p n-core -p n-headless -p n-protocol --lib --bin n-headless -- --test-threads=3
cargo test --offline --locked -j 4 -p n-core --test execution_memory analysis_history_allocation_budget -- --ignored --test-threads=1 --nocapture
cargo test --offline --locked -j 4 -p n-core --lib -- benchmark_10000_precomputed_signals quote_index_load_profile --ignored --test-threads=1 --nocapture
cargo test --offline --locked -j 4 -p n-headless --bin n-headless six_accounts_bursty_quotes_with_blocked_publisher -- --ignored --test-threads=1 --nocapture
```

### 本机调试构建结果

- 常规回归从 910 项增至 913 项，均通过。新增精确截点与换月、缺失与异常游标、六组 ATR 周期逐位对照。已有 WAL 快照锁重试、同品种串行、并发任务认领、历史修订重扫测试通过。默认忽略的 6 项中另跑 3 项，其余为加密备份、研究快照和 CTP 结算样本。
- 额外三项负载测试通过。复盘 1 万信号、18 万持有记录，10 次查询 P95 为 456.02 ms。行情索引 1 万条、826 ticks 档 P95 为 29.40 ms。六账户阻塞发布测试 20 轮最大耗时 47.00 ms。仅作本机观察，不能代替发布构建的服务器并发验收。
- [分配探针](../crates/n-core/tests/execution_memory.rs) 本次使用 rustc 链接 Cargo 已构建的调试库单独运行。1 万根合成线尾部定位累计申请 560,000 → 56 字节。ATR20 输出 160,000 字节，临时数组 80,000 → 160 字节，旧临时值按旧代码数组长度计算。
- 使用原工作区本地工具 `scripts/compare_night_memory.py` 对改动前后两个探针分别运行三次夜间定时器和空闲 K 线用例，限制两个逻辑处理器和 2 GiB。五账户离线备份只在临时副本上运行，六轮规范化数据库摘要一致。峰值工作集中位数 156,364 → 156,496 KiB，私有提交中位数 148,220 → 148,580 KiB。该负载未显示进程内存下降，不覆盖长期泄漏和双策略并行写入。

## 下一批接入条件

1. 先以现有 N 字形验证一个已收线快照供多个分析器借用。品种启用决定分析范围，账户只消费绑定的一个策略。按品种、周期、收线时间、修订与策略版本验证重试和去重，禁止为每个账户重读历史。
2. 接入关键区域前，分别验证增量与全量的一致性、换月预热、历史修订和故障重启。计算移出写事务，限制队列和缓存上限。并发压测同时观察 WAL 增长、锁等待、扫描积压、行情与风控延迟。
3. 服务器统一复盘，盘中增量、休市全量。独立信号和连续路径分开核对，连续结果筛选保持成交路径，支持实际成交对照。研究计算留在本地。
4. 实盘与 SimNow 同阶段共用执行机制。恢复时仅仍有效的信号可进入检查，策略独立配置超价保护，关键区域首版沿用 N 字形。此批未接通关键区域下单。
