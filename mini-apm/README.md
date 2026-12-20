# mini-apm

本地 APM 最小闭环：Java（`-javaagent` 字节码增强）+ Node.js（`--require`）+ Python（`sitecustomize`）三种探针，共用收集端、数据模型和 traceparent 传播。设计见 `../docs/design.md`。

控制台与 Rust 登录页可切换简体中文和 English。选择会保存在当前浏览器；分享 `/?lang=en#traces` 可直接打开英文链路列表。

Rust 7072 使用内嵌 DuckDB 时，可在「智能异常」按服务查看周期基线和弱异常，点击异常分钟查看根因候选、故障传播和采样影响范围，沿调用关系反查链路、慢 SQL 和应用日志。[触发条件和复测命令](../docs/production-ingest.md#adaptive-alerts)

Rust 7072 的上线检查见[磁盘保护和就绪检查](../docs/production-ingest.md#磁盘保护和就绪检查)与[离线备份和恢复](../docs/production-ingest.md#离线备份和恢复)。用查询凭据检查当前租户的 `/api/system/ready`。从 `/api/system/status?light=true` 的 `diskGuard` 查看数据卷与归档卷的空间、拒收次数和跳过的归档轮数。

## 快速开始

```bash
cd mini-apm
bash scripts/build.sh      # 离线构建（mvn -o -llr）+ 组装 dist/agent
bash scripts/start-all.sh  # collector(7070) + demo-order(8081) + demo-stock(8082) + node-demo(8083) + py-demo(8084)
```

然后：

| 验证点 | 命令 |
|---|---|
| 控制台 | 打开 http://127.0.0.1:7070/ |
| M1 类隔离（bridge 可见、ASM/agent 不可见） | `curl http://127.0.0.1:8081/agent/check` |
| 下单链路（order → stock） | `curl http://127.0.0.1:8081/api/orders/1`，加 `?fail=1`/`?slow=1` 看异常与慢请求 |
| M2 指标入库 | `curl "http://127.0.0.1:7070/api/metrics?service=demo-order&limit=2"` |
| Node 跨语言 | `curl http://127.0.0.1:8083/api/node`，然后 `curl http://127.0.0.1:7070/api/traces?limit=5` |
| Python 跨语言 | `curl http://127.0.0.1:8084/api/py`，同上 |

停止：`bash scripts/stop-all.sh`。各进程日志在 `mini-apm/logs/`，探针日志在 `dist/agent/logs/agent.log`。

## 当前进度

- M0 骨架、M1 注入与隔离、M2 指标数据通路：已完成并通过本地验证
- M3 HTTP 入口、M4 JDBC/HTTP 出口与跨进程传播：已完成；Node → Java → Java、Python → Java → Java 均为同一 traceId，父子关系和时间轴已验证
- M7 Node 探针、M8 Python 探针：已完成并通过跨语言验证
- M9 DuckDB 存储与链路、指标页面：M9-1/M9-2 已完成并验证；默认使用 DuckDB `data/mini-apm.duckdb`，四类数据幂等写入且重启可查，不默认双写 JSONL；本机已有 M9-3 迁移/查询 API、M9-4 页面，完整验收和 M9-5 容量基线待补，详见 `../docs/design.md` 第 11 节和 `../docs/progress.md`
- M5 Java 采样和断连保护已做本机测试，P99 开销仍在验收。M6 Linux 自动注入（WSL）待验证，需要先安装编译工具。

## Java HTTP 出口

使用 `HttpURLConnection` 发送 POST 或 PUT 时，探针在打开输出流前注入父 ID，读取响应时补齐状态和耗时。重复取流复用同一出口。未读响应的节点标记为 `mini_apm.incomplete`。[覆盖范围与验收](../docs/production-ingest.md#java-http-请求体与链路传播)

## Java 探针内存保护

单次请求包含大量 SQL 时，Java 探针默认最多记录 256 个节点（含根）。可在 `agent.conf` 设置 `trace.max.spans=32` 降低内存开销。节点过多或报文过大时，查看根节点的 `mini_apm.spans.dropped` 即可知道省略了多少个节点。省略节点不会阻止业务执行。

收集端不可用时，Java 探针按报文数和字节预算限制积压，默认按最大堆的 1/32 设置预算，范围 256 KiB 到 8 MiB。错误和慢请求有预留空间。超过预算时会丢弃遥测，业务线程无需等待收集端恢复。在 `agent.conf` 设置 `queue.bytes` 可进一步降低上限。新版 Rust 内嵌收集端支持自动协商，每次最多发送 64 条相邻链路。默认不等待凑批，设为 `batch.size=1` 可关闭合批。高频查看 Rust 收集端队列可用 `GET /api/system/status?light=true`，无需统计历史链路总数。详见[配置、丢弃计数与断连压测](../docs/production-ingest.md#java-探针内存与断连验收)。

检查业务 P99 时，可在 8082 空闲且两端已构建的环境运行 `python3 scripts/check-agent-overhead.py --diagnostics --output "$(mktemp -d)/diagnostics"`。结果中的 `gcOverlap` 会分别列出最慢 1% 请求与订单、库存和压测进程 GC 暂停的重叠次数。[验收方法与限制](../docs/production-ingest.md#验证链路采样和业务开销)

## Node.js 和 Python 探针内存保护

两个探针默认每进程最多积压 2 MiB、8192 条未完成报文，每次只发送一个请求。收集端故障时，普通报文会给错误和慢请求留出 1/8 的空间。小内存服务可先设 `MINI_QUEUE_BYTES=524288` 和 `MINI_TRACE_MAX_SPANS=32`。这只限制探针积压和单次请求记录的节点数。详见[配置、丢弃计数与断连验收](../docs/production-ingest.md#多语言探针队列与断连验收)。

## Node.js Fetch 与 Python ASGI

Node 探针自动跟踪内置全局 `fetch`。FastAPI 等 ASGI 3 服务用 `mini_python.asgi.TraceMiddleware(app)` 包裹最外层应用。已有 HTTPX 的服务可选择 `mini_python.httpx.AsyncHTTPTransport`，在同一条链路查看异步出口。[接入代码与并发验证](../docs/production-ingest.md#nodejs-fetch-与-python-asgi)

## HikariCP 连接池

在 Java 探针的 `agent.conf` 写入 `pointcut.hikari=true` 并重启应用。应用首次借连接后，在 **运行指标** 选中 Java 实例查看池用量和等待线程。使用 Rust 收集端还能从 **慢获取与失败请求** 进入链路，在 **告警中心** 配置按实例统计的超时告警。默认关闭，开启前建议先测本服务的请求开销。[参数、计数口径和复验](../docs/production-ingest.md#hikaricp-连接池监控)

## 慢 SQL

在 Rust 控制台的 **总览大盘 → 慢 SQL** 查看按 P95 排序的 JDBC 与 OTLP SQL 指纹。点 **最慢链路** 打开耗时最高的 Span，或选 **查看调用** 按耗时和错误过滤。配置实例别名后，可从调用行或 Span 详情直接查看 [PostgreSQL 和 MySQL 指标](../docs/production-ingest.md#从-sql-查看数据库指标)。也可从指标页点 **关联 SQL**，只查看该实例当前时间窗的调用。使用新版 Java 探针可避免驱动调试字符串中的绑定值。[接入、字段范围与复验](../docs/production-ingest.md#慢-sql-与链路定位)

在 **基础设施 → PostgreSQL 或 MySQL → 实例** 查看连接数和采样峰值。MySQL 另有运行线程数。点 **峰值告警**，填入适合该实例的阈值并保存。收到告警后选 **查看指标 → 关联 SQL**，可回到原实例和时间窗排查慢调用。[监控口径和真实数据库验证](deploy/infra/README.md#database-alerts)

## 告警值班

启动收集端后打开 [告警中心](http://127.0.0.1:7070/#alerts)。选择“待确认”处理新异常，确认后可从“已确认”继续跟踪。收集端每 30 秒评估一次，也可点击“立即评估”。窗口中有数据且恢复到正常范围后，事件转入“已恢复”。停用规则或调整阈值会将原条件下打开的事件归入“已关闭”。

列表支持按状态筛选和翻页，导航角标显示全局待确认数。历史事件的链路或指标按钮会打开触发时段。首次打开 v1 数据库时收集端会事务升级为 v2，历史重复事件仍可在“已关闭”中查询。

Rust 控制台支持按服务或实例设置维护静默。独立转发器可将告警分发给多个 HTTPS 接收器，各自重试并保留本地投递记录。可按接收人设置[未确认自动升级](deploy/infra/README.md#escalation-for-unacknowledged-alerts)，例如 5 分钟通知二线、15 分钟通知负责人。支持[按周轮值、临时替班与离线预览](deploy/infra/README.md#on-call-rotations)。[配置通知路由、静默和历史查询](deploy/infra/README.md#alert-routing-and-silences)

## 生产部署与接收压测

[生产参数与异常采集](../docs/production-ingest.md) 包含 DuckDB 持久卷、单实例部署、备份恢复、生产启动参数和 Java 异常配置。

构建后执行 `python3 scripts/benchmark-ingest.py`。脚本启动临时收集端并核对成功响应与数据库行数。传入 `--requests 50000 --warmup 0 --workers 32 --query-baseline` 可运行 5 万条链路和 24 小时指标查询基线。

默认存储仍是内嵌 DuckDB。需要隔离 Collector 和 DuckDB 进程时，可按 [Quack 试点](../docs/production-ingest.md#quack-试点) 配置可选后端。压测脚本 `python3 scripts/benchmark-quack.py --extensions <签名扩展目录>` 会创建临时存储和 Collector，核验批量提交、断线恢复和两个进程的 RSS 峰值。

## 基础设施监控

使用独立的 OpenTelemetry Collector 接入主机、Kubernetes 节点和 Pod、Kafka、Redis、PostgreSQL、MySQL 与 NGINX。在「基础设施」选择目标可以查看最近上报时间和历史曲线。[目标配置、部署与查询核对](deploy/infra/README.md)

在「基础设施 → Kafka」按消费组或主题筛选，查看积压趋势和分区覆盖情况。在趋势页点击「消费组缺测告警」，可单独监控某个消费组在指定主题上的完整采样。告警可直接打开触发时的窗口。[Kafka 采集配置与验收](deploy/infra/README.md#kafka-consumer-lag)

Rust 收集端支持按 Redis 实例评估命中率和淘汰数。从告警可打开触发时段的指标、查看带目标标识的客户端调用。[配置 Redis 告警与可选的 HTTPS 通知](deploy/infra/README.md#redis-alerts)

Linux 上可按 PID 或 PID 文件[启用独立进程采样](deploy/infra/README.md#linux-process-metrics)。在主机的「应用进程」里搜索服务，查看 CPU、常驻内存、线程和文件描述符，直接打开同一时段的实例链路。

在 Rust 控制台打开主机的「磁盘 I/O」或「网络接口」，搜索设备，查看吞吐量、IOPS、单次操作平均耗时、错误或丢包速率。可直接按设备[创建吞吐或耗时告警](deploy/infra/README.md#host-io)。

在 **基础设施 → 主机 → 查看指标 → 采集状态**，可按时间段分别查看主机与 Linux 进程采样，配置[各自的停报告警](deploy/infra/README.md#host-data-sources)。只启用实际部署的采集源。

对长期运行的主机、Kubernetes 实例或中间件，可在「基础设施」列表点击「缺测告警」，选择允许的停报时长。告警中心支持按规则名、服务、实例或指标标识搜索。[缺测规则与实测方法](deploy/infra/README.md#missing-metrics)

## Rust Collector 试点

Rust Collector 默认在回环地址的 7072 端口使用 HTTPS，沿用探针数据格式和控制台 HTML。多租户使用独立的内嵌 DuckDB 文件，单租户可通过 `MINI_STORAGE_BACKEND=quack` 试用独立存储进程。安装、启动和对照测试命令见 [Rust Collector 试点](../docs/production-ingest.md#rust-collector-试点)。

进入 [7072 日志中心](https://127.0.0.1:7072/#logs)，用查询凭据登录。默认搜索应用日志，可按级别、服务、实例和正文搜索 INFO、DEBUG、WARN 等消息，启动与后台日志可以没有链路。切换到“请求日志”可查路径。对带关联 ID 的应用日志，点“查看链路”定位节点。点“返回日志”恢复刚才的结果，点“查看关联日志”则按 Trace ID 与 Span ID 查看该节点的请求日志和应用日志。点“上下文”查看同一实例前后五分钟的应用日志。文件采集支持 JSON Lines 和 `--format text`，可按时间戳合并多行。内嵌库配置 `MINI_LOG_ARCHIVE_ROOT` 后同时查热库与按小时归档的 Parquet，来自文件的结果有“冷归档”标记。在“更多筛选”选择“中文分词（全部）”，输入 `订单失败` 可找到“订单处理失败”。支持按空格匹配全部词或任一词、排除短语和多级别组合查询。可选的中文倒排随写入增量更新，精确词表满后用固定大小的分钟位图缩小扫描范围。持续写入 Span 时按 Trace ID 失效相关缓存。滚动查询按日志级别跟踪可复用区间，自动归档会给正在执行的写入让行。可用[固定速率滚动窗口压测](../docs/production-ingest.md#固定速率滚动窗口)核对批量写入延迟、命中率和内存峰值。详见[混合读写复测](../docs/production-ingest.md#持续-span-写入与大词表混合复测)。清单可在线刷新。[自动分层和保留周期](../docs/production-ingest.md#自动冷热分层与保留周期)需单独配置，默认不自动迁移或过期清理。需先接入相应日志源。详见[应用日志接入、归档和千万条复测](../docs/production-ingest.md#日志中心)。

[千万级固定速率混合压测](../docs/production-ingest.md#固定速率滚动窗口)可加 `--max-archive-write-p95-ms 100 --max-rss-mib 500` 检查归档期间两路写入和收集端内存。详见[逐分区结果和局限](../docs/progress.md#466-批量写入长尾与归档提交停顿)。

macOS 和 Linux 可用 `DUCKDB_LIB_DIR=/path/to/duckdb bash scripts/package-rust.sh dist/collector-local` 离线打包。输出需为新目录，部署时将可执行文件和同版 DuckDB 动态库一起移动。证书、租户配置和数据库单独保管。详见[部署步骤](../docs/production-ingest.md#rust-collector-试点)。

Rust 内嵌 DuckDB 默认每租户复用 2 条读连接（`MINI_QUERY_CONNECTIONS`），查询与写入可同时进行。同一租户排队中的相同链路列表或指标快照请求会共享一次查询。打开 `/api/system/status?light=true` 可查看 `queryCoalescing` 中的排队、取数、编码耗时和大响应发送状态 `largeResponses`。基准数据生成及并发读写测试见[大数据量查询压测](../docs/production-ingest.md#大数据量查询压测)。

在「系统与存储」可查看[日志冷热容量、压缩率、归档进度、链路预留席位和保留策略](../docs/production-ingest.md#归档限速和存储视图)，也可分别查看遥测写入和告警操作的排队耗时、事务耗时、峰值和拒绝数。Rust 内嵌模式默认每租户使用一个独立告警连接和 8 个等待席位。内存紧张时可设置 `MINI_ALERT_QUEUE_CAPACITY=0` 并重启，恢复共用写队列。详见[配置与统计口径](../docs/production-ingest.md#告警队列与写入耗时)和[并发对照压测](../docs/production-ingest.md#告警与写入并发压测)。

遇到超时，可用租户查询凭据访问 `GET /api/system/status?light=true`。按 `storageTiming` 的慢操作时间定位写入、提交、查询或审计耗时，再核对客户端回执与入库条数。详见[分阶段定位超时](../docs/production-ingest.md#分阶段定位超时)。

7072 启动需要 TLS 证书、私钥及租户配置。每个租户配置上报、只读查询和管理凭据。Java、Node.js、Python 探针和日志采集脚本支持 `MINI_INGEST_TOKEN_FILE`。控制台以查询或管理令牌登录，登录、查询和管理请求写审计日志。应用日志正文和 Logger 在写入前脱敏。配置与持续混合压测命令见 [生产参数与异常采集](../docs/production-ingest.md#上报查询与管理鉴权)。

使用 `MINI_TLS_BUNDLE_DIR` 和 `scripts/publish-tls-bundle.py` 可以热轮换证书。`scripts/archive-audit-s3.py` 提供 S3 Object Lock 集中归档和链校验。`scripts/benchmark-rotation-soak.py` 可执行双租户 24 小时持续验收，并在运行中换证。

设置 `MINI_OTLP_PORT=4318` 后，标准 OpenTelemetry 客户端可以通过独立 HTTPS 端口上报链路、应用日志及指标。运行时指标页支持标准 JVM 指标和 HTTP 请求直方图。协议、鉴权与 [SDK 接入和混合压测命令](../docs/production-ingest.md#otlphttp-接入)见部署文档。
