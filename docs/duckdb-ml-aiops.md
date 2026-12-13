# DuckDB-ML 与 mini-apm 的 AIOps 试验

2026-12-13 · 本机离线回放 · 未接入生产告警

**建议先用 DuckDB 原生 SQL 按负载分桶，动态判断请求 P95 是否异常。** 当业务需要同时考虑流量、资源饱和度、时段等多个因素时，再用独立进程评估 `ml` 扩展。此处记录离线选型。后续 7072 已接入[原生 SQL 动态告警](production-ingest.md#adaptive-alerts)，未加载 `ml` 扩展。

## 选型依据

本次评估的是 [alitrack/duckdb-ml](https://github.com/alitrack/duckdb-ml)，在 [DuckDB 社区扩展目录](https://duckdb.org/community_extensions/extensions/ml) 中名为 `ml`。它能在 SQL 内训练模型并批量预测，无需 Python 运行时。上游 README 标注 MIT。当前仓库没有打包扩展二进制，若随商业版本分发，仍需核对实际版本的授权和第三方依赖清单。

本机为 macOS ARM64，使用项目现有 DuckDB JDBC 2.0.1.0 和 Rust 收集端同版动态库，引擎均为 v2.0.1。通过社区安装命令取得 `ml` v0.2.3。该版本中 `ml_train_model` 的第三个参数是目标数组，第四个是特征矩阵，`ml_predict_batch_value` 一次返回一批预测。示例用有序数组和分钟主键检查结果，避免预测与原记录错位。

### 租户边界

在同一进程创建两个独立的内存数据库 A、B，使用同一路径下的扩展。B 启动时模型数为 0。A 创建表并训练一个简单线性模型后，B 查不到 A 的表，却看到 1 个模型，并能用 A 的模型将输入 2.5 预测为 25.0。换一个进程后初始模型数重新变为 0。通过 JDBC 和收集端所用动态库的 C 接口均复现了跨库可见性。这个试验没有使用真实租户数据。

上游[架构说明](https://github.com/alitrack/duckdb-ml)描述了进程内的全局模型注册表。独立数据库文件、连接或模型名前缀不足以隔离模型。试验结论只针对所测版本及加载方式。运行候选模型时，一个进程只处理一个租户，结束即退出。训练及校准窗口、特征顺序、版本和结果应可重放，进程重启后按版本重新训练。

### 实测效果

每组生成 2880 个一分钟窗口，模拟同一服务的归一化负载和请求 P95。前 1440 分钟拟合，接下来 720 分钟用实际值减预测值的第 99 百分位数确定阈值，最后 720 分钟评估。固定阈值直接使用校准期 P95 序列的第 99 百分位数。评估期注入三段各 12 分钟的延迟，分别增加 25、50、12 ms。第二组只改变评估期负载的中心、振幅和周期。异常标签仅用于最后计数。

下表每格为 **命中 / 误报 / 漏报** 的分钟数。每组有 36 个异常分钟和 684 个正常分钟。连续异常尚未合并成事件。

| 方法 | 周期负载 | 流量分布变化 |
| --- | ---: | ---: |
| 固定阈值 93.23 ms | 10 / 8 / 26 | 12 / 7 / 24 |
| DuckDB 原生线性回归 | 16 / 8 / 20 | 16 / 7 / 20 |
| ml 线性回归 | 16 / 8 / 20 | 16 / 7 / 20 |
| ml 线性回归加负载平方项 | 35 / 11 / 1 | 35 / 9 / 1 |
| DuckDB 原生分桶中位数 | 36 / 6 / 0 | 36 / 12 / 0 |

在这两组数据里，SQL 按每 5 个百分点负载分桶，拟合桶内典型延迟。第二组中，加入平方项比 SQL 分桶少误报 3 分钟，多漏报 1 分钟。两种线性回归的逐点预测在 0.0001 ms 内一致。试验使用已知负载曲线，没有模拟采样率变化、突发冷启动、稀疏服务或多租户压力。不能据此推算真实事件的准确率。

使用 OpenJDK 21.0.7、`-Xmx64m`、DuckDB 单线程和 `memory_limit='64MB'`，交替启动五对独立进程，预先编译并缓存扩展。`/usr/bin/time -l` 测得纯 SQL 三种方法的进程峰值 RSS 中位数 96.09 MiB，增加两种 ml 方法后为 136.30 MiB。差值约 40.2 MiB，包括额外计算和运行时，不能当成扩展常驻大小。DuckDB 的 [memory_limit 只约束缓冲管理器](https://duckdb.org/docs/2.0/operations_manual/limits.html)。未与 32 并发收集端同时压测，不能将这两次独立测量当成联合内存验收。

## 复现

从 `mini-apm/` 执行，需 JDK 17 或以上和项目构建出的 JDBC 驱动。全部数据在内存生成。无参数运行只使用原生 SQL。

```bash
work=$(mktemp -d)
javac --release 17 -d "$work" scripts/fixtures/AiopsBaseline.java scripts/fixtures/AiopsRegistryCheck.java
cp_path="${work}:collector/target/lib/*"
java -Xmx64m -cp "$cp_path" AiopsBaseline
```

可选扩展仅在显式传入 `--install` 时安装到指定的试验缓存。首次需要联网，后续从相同缓存加载。留意输出的引擎、平台和扩展版本，社区仓库可能更新。手动下载的文件曾在本机被签名检查拒绝，以下社区安装方式成功。保留 [DuckDB 签名检查](https://duckdb.org/docs/2.0/operations_manual/securing_duckdb/securing_extensions.html)，不使用未签名扩展。扩展是本机原生代码，生产任务仍需操作系统级隔离。

```bash
java -Xmx64m -cp "$cp_path" AiopsBaseline "$work/cache" --install
java -Xmx64m -cp "$cp_path" AiopsBaseline "$work/cache"
java -Xmx64m -cp "$cp_path" AiopsRegistryCheck "$work/cache"
```

## 建议接入顺序

1. **分钟聚合**。先复用 [alerts.rs](../mini-apm/collector-rust/src/alerts.rs) 中 `p95_ms`、`error_rate` 的过滤条件和时间单位。按租户、服务和完整分钟生成请求数、P95、错误率和样本覆盖率。只处理已结束的窗口。若仅有采样链路，区分观测到的链路数和实际请求量。保留现有硬阈值告警。样本不足、负载超出历史覆盖或采集缺失时跳过动态判断。
2. **旁路评估**。将每个租户的有限聚合窗口交给独立任务。按 [DuckDB 并发模型](https://duckdb.org/docs/2.0/connect/concurrency.html)，不要让外部任务直接打开收集端正在写的内嵌文件。使用有行数上限、按租户授权的聚合快照。排队超限时跳过旧窗口，训练失败不影响应用上报。任务只接收数值和必要维度，不传原始日志、请求参数或堆栈。
3. **证据关联**。输出实际 P95、预期值、阈值、样本数、模型版本和异常区间。由原有租户鉴权查询异常时段的慢 SQL、错误链路和对应日志。相关性作为排查线索，自动处置保持关闭。
4. **生产前验证**。先只记录结果，按不同服务和发布时段回放已确认事件，比较每服务每天误报、事件召回、首次发现延迟、缺数行为和漂移。再与 [固定速率混合压测](production-ingest.md#固定速率滚动窗口) 同跑，分开记录两个进程及同时刻总 RSS、搜索与链路 P95、写入 P99 和队列。低内存部署优先评估 SQL，扩展需要证明收益后再启用。
