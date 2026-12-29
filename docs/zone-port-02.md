# 关键区域展示与监控 · PORT-02

2026-12-30，工程版 T1.8.2-eng.2。父版 [PORT-01](zone-port-01.md) / f9fc829，父版归档 SHA-256 为 `9dd49cd5a22d05cd349280fd052fdebb25a82cdb08adfaf9578e494c9b4f4b36`。分析器及游标兼容标识保持 T1.8.2-eng.1，未改动研究主版 T1.8.1、选区或反应规则。A 未冻结。只使用合成数据做工程测试，无新增研究样本或收益回测。未接入下单，未部署。

## 使用

行情图顶部打开「关键区域监控」，也支持路由 `#/zones/RB0`。左侧列出启用品种，可搜索代码或只看未追平。中央复用 KLineChart 展示已收线 15m、A/B/C 区域及核心，价格已由 tick 转为报价。虚线表示原区域已收破。右侧显示当根反应、D-S1、R-C5 和最近事件。点击事件只展示截至当根的行情，固定一份本地快照，直到切换品种或返回最新。区域左端仅表示现有事件记录能确认的连续显示区间，不能据此推断首次形成时间。事件早于图表窗口时提示超出范围。

当前一页最多保留选中品种的实时和固定历史两份快照。页面前台每 5 秒取摘要，按品种、写入代次、状态和版本变化刷新详情。强制刷新只读数据。隐藏后暂停轮询，离开后释放定时器。刷新失败保留上次结果并提示。旧服务端不支持新接口，需要配套升级。运行环境仍需要 Node。

## 监控口径

- 认证读取 `GET /api/v2/signals/zone-monitor`。一个摘要查询返回所有启用品种，无逐品种事件查询。心跳及耗时只驻留在服务进程，停用品种在下一轮移除。运行中显示本次已耗时，其余显示最近一次计算耗时。重试次数随进程重启或品种移除清零。心跳达到 45 秒显示超时，仅指分析调度状态。
- 重用 `GET /api/v2/signals/zones/:symbol`，可选 `?chart=true`。同一个图表池读事务获取状态、最近 50 条稀疏事件和截至分析端点的最近 600 根同合约 K 线，结束事务后组装 JSON。序列或最小变动价位已修订时不混画旧区域与新线。未指定 chart 时保留原轻量查询。
- 追平表示已处理当前库内可见收线。行情源是否在线需另看行情监控。无数据、排队、预热、计算中、追平及失败退避分别显示。错误原因分类返回，原始异常只写服务日志。没有新增数据库表或心跳写入。
- [调度实现](../crates/n-core/src/service/zone_observer.rs)与[测试](../crates/n-core/src/service/zone_observer/zone_load.rs)共用 zone_cycle。单消费者按品种轮转，原有两个计算许可由 N 和关键区域共享。服务外层空闲休眠 10 秒，补算间隔 250 毫秒，失败品种退避 30 秒。

## 验收

本机 Windows 调试构建，Node 20.11.1。常规回归 922 项通过，9 项默认忽略。关键区域专项 5 项通过，含两项常规用例。服务和 Tauri 客户端 cargo check 通过，保留 quote_route 和 state 中已有的未使用代码警告。npm run build 通过。独立 Chrome 合成组件测试在 1250×760 和 520×860 下验证了渲染、筛选、品种切换、断线恢复、事件定位与固定快照。组件测试模拟客户端 API，未连接真实 Tauri 桌面进程或生产服务器。

按仓库 symbols.txt 全部 22 个品种同时入队。每品种 600 根合成 15m 加两批各 1 根增量。独立临时磁盘 WAL 数据库和只读池，同时跑 N 分析、两路监控与图表读取、一路独立 settings 小写入。每轮检查全部端点、失败数、空转不重复提交及 pattern_events 为空。测试不计入批前造数、轮间休眠、HTTP 传输及桌面渲染。不是 22 个 Node 并行。下表为最终回归和独立采样两次运行的范围。

| 每轮 | 总耗时 | 组合读 P95 | 竞争写 P95 | N 分析 P95 |
| --- | --- | --- | --- | --- |
| 冷启动两轮合计 | 11.30–11.62 s | 17.36–19.23 ms | 0.55–0.56 ms | 98.41–98.47 ms |
| 第一次增量 | 1.84 s | 17.70–19.07 ms | 0.62–0.66 ms | 1.30–1.51 ms |
| 第二次增量 | 1.78–1.82 s | 19.79–22.90 ms | 0.54–15.11 ms | 1.26–1.91 ms |

两次合计 818 次组合读、951 次竞争写。单笔最慢写入 25.25 ms，单轮写入 P95 最高 15.11 ms。指标包含连接获取和任务调度，不能直接归因于 SQLite 锁等待。无失败、重复推进或未追平品种。每轮前后 WAL 文件大小均为 4,297,192 字节，未测内部复用页数。末轮共享分析历史缓冲区 953,568 字节，22 个压缩检查点合计 28,578 字节。10 ms 间隔采样测试进程与 Node 子进程，合计 RSS 峰值约 60.5 MiB，子进程最多一个。合成波动较规律，短时测试无法证明长期无泄漏、实盘延迟或服务器容量。部署前应观察高波动行情、长合约历史和长期 WAL 检查点表现。

## 复现

在 H 盘工作树根目录执行，核对下列路径属于本分支。采样工具依赖 Python psutil。

```powershell
$env:CARGO_TARGET_DIR = Join-Path $PWD 'target'
$env:TEMP = Join-Path $env:CARGO_TARGET_DIR 'temp'
$env:TMP = $env:TEMP
New-Item -ItemType Directory -Force $env:TEMP | Out-Null
cargo check --offline --locked -j 4 -p n-trend-analyzer -p n-headless
cargo test --offline --locked -j 4 -p n-core -p n-headless -p n-protocol --lib --bin n-headless -- --test-threads=3
cargo test --offline --locked -j 4 -p n-core --lib zone_ -- --include-ignored --test-threads=1 --nocapture
$core = Get-ChildItem target/debug/deps/n_core-*.exe | Sort-Object LastWriteTime -Descending | Select-Object -First 1
python scripts/profile_zone_load.py $core.FullName
npm run build
```

可回退至 f9fc829。无新数据库迁移，保留原分析检查点。
