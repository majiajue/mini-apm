# 探针、收集端与 DuckDB 的内存隔离设计

2026-12-10。首期按 Java 优先、单客户部署设计。采集端指加载在业务进程里的探针，收集端指独立接收并持久化遥测的服务。本页的新增内存预算和故障策略是待实现、待验收的设计。

```mermaid
flowchart LR
    A["业务 JVM<br/>Agent：采样、限额、异步上报"] -->|"有界 HTTP / gzip"| C["独立 Collector<br/>限流、校验、批量写入"]
    L["应用 stdout / 文件"] --> P["独立日志采集器<br/>按 traceId 关联"]
    P --> C
    C --> D[("DuckDB<br/>单写进程、持久化卷")]
    C --> Q["查询 API / 控制台"]
```

## 当前实现与风险

- DuckDB JDBC 已经只加载在收集端。Java Agent 的导出队列有条数上限，后台线程负责网络发送，但入口请求会累积子 span，在结束时构建完整 JSON，再尝试入队。长请求、高扇出和大字段仍可能耗尽业务 JVM 的内存。队列和已取出的重试批次需要同一个字节预算。[Tracer.java](../mini-apm/agent-core/src/main/java/mini/apm/agent/trace/Tracer.java) · [Exporter.java](../mini-apm/agent-core/src/main/java/mini/apm/agent/Exporter.java)
- Node.js 的导出循环同步 gzip，并为每组 trace 发起请求，当前缺全局在途预算与请求截止时间。Python 也要验证在途副本、序列化和线程上下文的预算。三种探针采用共同的限制语义，分别验收各自的运行时行为。[Node.js 探针](../mini-apm/node-agent/mininode.js) · [Python 探针](../mini-apm/python-agent/mini_python/__init__.py)
- 收集端已有单请求解压上限、有界任务队列和超载拒绝。仍需限制并发解析总字节、解析后的对象体积、事务总字节和查询结果。DuckDB 的 `memory_limit` 主要约束缓冲管理器，JVM 堆、查询中间结果、JDBC 原生分配及页缓存需另留余量。[DuckDB 内存问题说明](https://duckdb.org/docs/current/guides/performance/oom)

## 探针的行为约束

| 位置 | 设计约束 |
|---|---|
| 分配前 | 在入口决定正常流量的采样。为活动 trace、总 span 数和有界字段预留进程级预算，申请失败就走轻量计数路径。限制每条 trace 的 span 数、深度、属性数量和单字段大小。完成、取消、超时或抛错时释放上下文及预算。 |
| 慢请求与异常 | 请求开始时保留固定大小的摘要所需字段，结束后再按结果决定是否导出。额外明细受同一预算约束，超限时保留入口、已保留的失败节点或异常摘要，并记录截断原因。未保留完整上下文时沿用有效的传播上下文。 |
| 进入发送队列 | 使用非等待入队，条数与字节双限。字节预算覆盖排队及在途重试，压缩、编码和临时副本另有固定预算。业务线程只交付受限数据，工作线程负责序列化、压缩和网络。 |
| 超时或后端过载 | 后台出口限制并发、批大小、总重试时间和保留时长。遇到 `503` 考虑 `Retry-After`，以带抖动的退避暂缓发送，在恢复时限速。先降低普通 trace 的采样并丢弃过期数据，为异常摘要预留小配额；配额耗尽同样丢弃。 |
| 日志 | 应用 stdout 或文件交给独立进程采集。应用侧最多关联 traceId 与有限的异常字段，避免复制日志正文到每个 span。 |

Java 首轮压测可用每条最多 128 个 span、编码后最多 64 KiB、排队及在途合计最多 8 MiB、一个上报工作线程作为起始参数。另给活动 span 和临时缓冲分配预算，计算对象与缓冲真实开销。上述数字是待验证的测试设定。按字节拒绝和截断应发生在分配或逐步编码时，单靠编码后检查会保留峰值分配。

## 收集端和 DuckDB 的隔离

1. **独立进程和资源组。** Linux 上给 Collector 分配独立 cgroup，容器部署优先独立工作负载和内存额度。有强隔离要求时使用独立主机或节点。一个 DuckDB 文件有一个读写进程，使用本地持久卷。 [Linux cgroup v2](https://www.kernel.org/doc/html/latest/admin-guide/cgroup-v2.html) · [DuckDB 并发模型](https://duckdb.org/docs/current/connect/concurrency)
2. **读入前申请额度。** 对解压阶段限制并发及总字节，分段读取或使用受限流式解析。单请求超限返回 413；系统预算用尽返回 503，写队列也按条数和保留字节拒绝。额度持有到对应对象释放，覆盖正在写的批次和已超时但仍在执行的写入。事务提交后返回 200。
3. **给查询和原生内存留余量。** 分开控制查询和写入并发。限制查询时间窗、结果行数和结果字节，超长范围先聚合。一个 2 GiB 独立试点容器可从 JVM `-Xmx512m`、DuckDB `MINI_DUCKDB_MEMORY_MB=512`、`MINI_DUCKDB_THREADS=2` 开始压测，剩余额度留给 JVM 非堆、原生分配、页缓存及峰值。给临时目录、WAL 和持久卷设置独立磁盘预算，按容器实际峰值调参。 [DuckDB 资源限制](https://duckdb.org/docs/current/operations_manual/limits)
4. **将额外可靠性放在进程外。** 第一版可直连中央 Collector。若需要断网缓冲，再加宿主机或节点上的采集网关，给它独立内存、磁盘、队列和留存上限。网关的转发 WAL 负责等待下游可用，DuckDB WAL 负责恢复数据库事务。引入网关时明确向探针返回 200 的承诺是本地持久化，还是中心库已提交。 [OpenTelemetry Collector 可靠性](https://opentelemetry.io/docs/collector/resiliency/)

## Quack 远程存储 PoC

Quack 可把 DuckDB 引擎、数据库文件和 WAL 放到独立进程，Collector 通过内存型 DuckDB JDBC 连接执行 `ATTACH` 和 `CONNECT`。`CONNECT` 将 SQL 路由到存储端，Collector 仍需为本地 JDBC、解压、JSON、队列和结果集设置预算。部署时给远程 DuckDB 进程独立的内存及磁盘限额，文件由一个存储进程持有。Collector 延续事务提交后返回 200，并在不可用或预算耗尽时返回 503。Quack 本身目前是 Beta。 [Java 连接方式](https://duckdb.org/docs/2.0/clients/java/connecting#connecting-to-a-quack-server) · [Quack FAQ](https://duckdb.org/quack/faq)

2026-12-10 独立 JVM 冒烟使用项目现有 JDBC 2.0.1.0（运行时 v2.0.1）、官方 `quack` 和 `httpfs` macOS arm64 扩展、回环端口及临时数据库。自动安装扩展失败后从官方仓库取得对应平台的扩展文件，使用驱动默认签名验证直接加载。

| 检查 | 结果 |
|---|---|
| `ATTACH` 与 `CONNECT` | 通过，`SELECT current_setting('threads')` 确认查询读取远端引擎配置。 |
| JDBC Statement 与显式事务 | 测试表 DDL、trace/span 联合提交、提交前独立查询连接不可见、重复去重、回滚和远程 P95 通过。 |
| 服务进程故障与恢复 | 强制终止服务进程后，原连接的查询收到 SQL 异常。重启并新建连接后，已提交的 trace/span 可读。测试未模拟网络黑洞或提交响应丢失。 |
| 当前 JDBC 参数化 SQL | `CONNECT` 下调用 JDBC 参数绑定得到 `Parameter index out of bounds`。仅 `ATTACH` 加 `USE` 时，prepare 得到参数 1、2 尚未提供的错误。现有存储的读写 SQL 大量使用这一接口。 |
| JDBC Appender | `ATTACH` 加 `USE` 能构造 appender，flush 时远端返回 SQL 解析错误。连接后使用相同远程 catalog 的 appender 在创建阶段失败。 |

已实现显式开启的 Quack 后端。Collector 在固定 SQL 模板中渲染类型化表达式，文本先做 UTF-8 十六进制编码。链路、指标、事件和进程使用分段的集合写入，在一个远端事务中校验重复键、落库并更新已注册进程的最后见到时间。查询使用独立远端会话，复用现有过滤逻辑。运行期故障由下一次请求重建对应会话。远端提交结果不明时向上报方返回 503，由原 ID 的幂等重试确认结果。部署方式和实测边界见 [Quack 试点](production-ingest.md#quack-试点) 和 [实施进度](progress.md)。

## 实施顺序与验收

1. Java 先做全局活动 span 预算、字段与对象上限、导出队列与在途共用字节额度。Node.js 优先补并发和请求截止时间，移出同步压缩；Python 补对应额度。公开活动 span、队列条数和字节、在途数、重试年龄、采样率及分原因的丢弃计数。
2. 收集端补解析与事务字节额度、查询隔离及资源组部署。报告探针额外堆与 RSS、分配率、GC、业务 P99 和错误率，以及收集端容器内存、队列字节与拒绝率。
3. 用相同 JVM 参数比较无探针、探针正常及探针降级三组。演练收集端持续不可用、后端持续 503／慢响应、磁盘满、超大 gzip、查询与写入并发以及单请求大量子 span。以业务成功率、P99 和内存曲线验收，探针预算命中后内存应趋稳、丢弃计数增加，恢复时发送速率应受控。真实业务阈值按现场负载确定。
