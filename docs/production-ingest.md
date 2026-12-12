# 收集端生产参数与异常采集

## 部署方式

进程隔离、探针分配上限和过载降级的后续设计见 [探针、收集端与 DuckDB 的内存隔离设计](agent-collector-memory.md)。

默认部署中，收集端与 DuckDB JDBC 在同一个 JVM 中，一个收集端进程持有一个数据库文件，查询使用独立连接。Linux 部署时，将数据目录放在持久化的本机 SSD 或单挂载块存储上。容器升级串行停止旧实例再启动新实例，避免两个副本同时打开同一文件。DuckDB JDBC 保持项目固定的 2.0.1.0，离线交付包同时校验 jar 和对应平台的原生库启动。 [DuckDB 并发模型](https://duckdb.org/docs/current/connect/concurrency)

收集服务与反向代理同机时监听回环地址。反向代理负责 TLS、读写超时和路由隔离。Java Collector 7070 的访问控制由反向代理负责。Rust Collector 7072 自身校验上报、查询和管理权限。

事务返回 HTTP 200 表示该批已提交。HTTP 503 表示拒绝、提交失败或等待超时，可能出现客户端超时而数据库随后完成提交，允许按原 ID 重试。重复 trace、span、指标和事件沿用既有幂等键。生产监控同时观察磁盘可用量、数据库与 WAL 文件大小、写队列深度、503、失败事务和探针发送失败。DuckDB `memory_limit` 约束缓冲管理器，容器限制还需要考虑 JVM 堆、JDBC/native 内存和文件缓存。 [DuckDB 配置](https://duckdb.org/docs/current/configuration/overview) · [DuckDB 内存限制](https://duckdb.org/docs/current/operations_manual/limits)

备份时先停止新流量，向收集端发送 TERM，等待退出后复制数据库文件，验证备份可在另一个目录启动并抽查 trace、指标和告警。进程管理器的停止宽限时间可从 45 秒起调，覆盖 HTTP 停止与写线程等待。崩溃恢复前需保留数据库及遗留 WAL。磁盘预算覆盖数据库、WAL、查询临时文件和备份空间。留存默认关闭，启用前按客户留存要求和清理实测确认。清理历史后的磁盘高水位以实测为准。

## 收集端参数

以下是一台独立试点机的起始配置，需按内存预算、平均 span 数、峰值并发和代理超时调整。

```bash
export MINI_BIND_ADDRESS=127.0.0.1
export MINI_HTTP_WORKERS=16
export MINI_INGEST_MAX_MIB=4
export MINI_WRITE_QUEUE_CAPACITY=10000
export MINI_WRITE_BATCH_SIZE=500
export MINI_WRITE_FLUSH_MS=10
export MINI_WRITE_TIMEOUT_MS=10000
export MINI_DUCKDB_THREADS=4
export MINI_DUCKDB_MEMORY_MB=2048
export MINI_DUCKDB_TEMP_LIMIT_MB=8192
export MINI_RETENTION_HOURS=0

java -Xms512m -Xmx2g -cp 'collector/target/collector.jar:collector/target/lib/*' \
  mini.apm.collector.CollectorMain 7070 /var/lib/mini-apm
```

| 参数 | 默认 | 用途 |
|---|---:|---|
| `MINI_STORAGE_BACKEND` | `embedded` | 显式设为 `quack` 启用试点后端 |
| `MINI_BIND_ADDRESS` | `0.0.0.0` | 现有接入地址兼容。代理同机的生产配置示例使用回环地址 |
| `MINI_HTTP_WORKERS` | 8 | HTTP 工作线程。HTTP 等待队列最多为 4 倍工作线程数，饱和时由分发线程接手形成背压。上报和查询共用入口 |
| `MINI_INGEST_MAX_MIB` | 8 | 每个遥测请求解压后的大小上限，超过返回 413。Quack 试点固定为 1 MiB。代理仍需设置请求体上限和读取超时 |
| `MINI_WRITE_QUEUE_CAPACITY` | 10000 | 待写任务数，满时返回 503 和 `Retry-After`。任务数与字节内存占用需要分别预算 |
| `MINI_WRITE_BATCH_SIZE` | 500 | 每事务最多处理的任务数，每个任务可包含多个 span 或指标点 |
| `MINI_WRITE_FLUSH_MS` | 10 | 首任务入批后的最长合批等待，替代此前固定的 200 ms |
| `MINI_WRITE_TIMEOUT_MS` | 10000 | HTTP 写任务提交的等待上限。现有 Java exporter 默认单次读取超时 5000 ms，客户端更早超时的场景应依靠重试和幂等 |
| `MINI_DUCKDB_THREADS` | 0 | 引擎内部线程数，0 使用 DuckDB 默认值 |
| `MINI_DUCKDB_MEMORY_MB`、`MINI_DUCKDB_TEMP_LIMIT_MB` | 0 | 引擎缓冲管理器和临时文件空间上限。0 使用 DuckDB 默认值 |
| `MINI_RETENTION_HOURS` | 0 | 0 关闭。非零按既有定时任务清理早于窗口的链路、指标和事件 |

`GET /api/system/status` 报告 `queueCapacity`、`writeBatchSize`、`writeFlushMs`、`committedBatches`、`rolledBackBatches`、`rejectedWrites` 和 `ingest`。内嵌模式同时报告 `walSizeBytes`。事务和请求计数自进程启动起累计。请求计数按 HTTP 上报次数统计，重复上报也可能得到 200。写事务计数还覆盖告警评估等写任务，和遥测行数含义不同。

## Quack 试点

Quack 是 Beta 后端。准备与运行时 DuckDB v2.0.1 和操作系统架构匹配的官方签名扩展 `httpfs.duckdb_extension`、`quack.duckdb_extension`，将解压后的文件放入同一目录。用权限为 0600 的文件保存双方共享的 24–128 字符 URL 安全随机 token。在 `mini-apm/` 执行离线构建后，分别在两个终端启动。

```bash
# 两个终端都设置这两个变量
export MINI_QUACK_EXTENSION_DIR=/path/to/signed-extensions
export MINI_QUACK_TOKEN_FILE=/path/to/token

# 终端一，独立存储进程。参数为数据库文件、端口、DuckDB 内存设置和引擎线程数
java -Xms32m -Xmx128m -cp 'collector/target/collector.jar:collector/target/lib/*' \
  mini.apm.collector.storage.QuackServerMain /var/lib/mini-apm-quack/telemetry.duckdb 9494 256 2

# 终端二，Collector。7071 用于与默认 7070 服务并行试用
MINI_STORAGE_BACKEND=quack MINI_QUACK_URI=quack:127.0.0.1:9494 MINI_BIND_ADDRESS=127.0.0.1 \
  java -Xms32m -Xmx256m -cp 'collector/target/collector.jar:collector/target/lib/*' \
  mini.apm.collector.CollectorMain 7071
```

本地入口仅绑定回环。跨主机试点通过受控内网和 TLS 反向代理，数据库文件和 WAL 在存储进程一侧备份和监控。给两个进程独立的容器或 cgroup 内存预算，测量 RSS 与容器内存后调整，给各自的 JVM 堆、原生内存与文件缓存留空间。PoC 的 Collector 使用 1 MiB 解压请求上限，存储端临时文件上限为 2 GB。JSONL 导入器继续离线操作本地文件，可在单独存储进程启动前准备目标文件。 [Quack 安全模型](https://duckdb.org/docs/2.0/quack/security) · [Quack Beta FAQ](https://duckdb.org/quack/faq)

`GET /api/system/status` 在 Quack 模式报告 `backend=quack`、读写会话成功创建次数 `quackReadConnections`、`quackWriteConnections`、已提交遥测批次 `quackTelemetryBatches` 和现有队列计数。远端文件大小为 `null`，在存储侧采集。Linux/macOS 上可用如下命令启动一次性双进程测试，含并发读写、故障恢复、幂等与双进程 RSS 采样。

```bash
python3 scripts/benchmark-quack.py --extensions "$MINI_QUACK_EXTENSION_DIR" --requests 10000 --workers 16
```

## Rust Collector 试点

从 DuckDB v2.0.1 发布包准备与目标平台匹配的共享库和头文件。Rust 客户端版本固定为 `duckdb 1.20001.0`，通过 `Cargo.lock` 固定其他构件。首次可用 `cargo fetch --locked --manifest-path collector-rust/Cargo.toml` 准备缓存，后续构建离线。macOS/Linux 示例从 `mini-apm/` 执行。 [DuckDB v2.0.1 发布包](https://github.com/duckdb/duckdb/releases/tag/v2.0.1)

```bash
export DUCKDB_LIB_DIR=/absolute/path/to/duckdb-shared-libs
export RUSTFLAGS="-C link-arg=-Wl,-rpath,$DUCKDB_LIB_DIR"
cargo build --release --locked --offline --manifest-path collector-rust/Cargo.toml
export MINI_TLS_CERT_FILE=/run/secrets/apm-fullchain.pem
export MINI_TLS_KEY_FILE=/run/secrets/apm-key.pem
export MINI_TENANT_CONFIG=/run/secrets/apm-tenants.json
collector-rust/target/release/mini-apm-collector 7072 data/collector-rust
```

7072 默认监听 `127.0.0.1:7072`，在进程内终止 TLS，要求证书链和私钥，握手超时 5 秒。为客户端实际使用的 DNS 名称或 IP 签发证书，将签发 CA 配置到客户端信任链。Java 可给探针所在 JVM 配置 `javax.net.ssl.trustStore`，Node.js 可设 `NODE_EXTRA_CA_CERTS`，Python 探针和日志脚本可设 `MINI_COLLECTOR_CA_FILE`，日志脚本也支持 `--ca-file`。部署私钥和租户配置文件时仅授权给 Collector 运行账号。固定文件模式下，证书和凭据更新后依序重启进程。

### 证书热轮换

管理模式使用 `MINI_TLS_BUNDLE_DIR` 代替固定的 `MINI_TLS_CERT_FILE` 和 `MINI_TLS_KEY_FILE`。使用发布脚本检查证书链、目标域名或 IP、私钥、服务用途和剩余寿命，再原子切换 `current`。Collector 每 2 秒观察版本，成功加载后新建连接使用新证书，已建立连接继续使用原 TLS 会话。加载失败时进程日志出现 `tls_reload_rejected`，已加载证书继续提供服务。用与正式客户端相同的信任库重新发起握手，核对新证书指纹，再确认正式流量。切换到新 CA 时应先部署重叠的信任链。

```bash
python3 scripts/publish-tls-bundle.py --directory /run/mini-apm/tls \
  --revision 2026-12-rotation-01 --chain /run/secrets/apm-fullchain.pem \
  --key /run/secrets/apm-key.pem --ca /run/secrets/apm-trust.pem \
  --name apm.example.internal --openssl /usr/bin/openssl
export MINI_TLS_BUNDLE_DIR=/run/mini-apm/tls
export MINI_TENANT_CONFIG=/run/secrets/apm-tenants.json
collector-rust/target/release/mini-apm-collector 7072 data/collector-rust
```

首次启用管理模式需要把 Collector 启动一次。后续更新使用新的版本号。旧版本保存在受保护的 `revisions` 目录，可用重新验证的旧材料发布新版本以回退。租户凭据轮换仍需重启。

多租户模式使用每租户独立的内嵌 DuckDB 文件、读取连接和写入队列。把已有单租户部署的凭据配置到 `default`，即可访问原路径 `data/collector-rust/mini-apm.duckdb`。其他租户位于同一数据目录下的 `tenants/<tenant-id>/mini-apm.duckdb`。备份和恢复必须关联租户 ID。将数据目录授权给专用运行账号，并使用持久本地卷。

状态接口报告所属租户和该租户的库大小、行数及队列状态。`queueBytes` 按等待提交和正在提交的解压请求统计。`queueDepthPeak` 和 `queueBytesPeak` 是进程启动以来的队列峰值。多租户部署按租户数划分 HTTP 并发、写队列条数和字节预算，以及 DuckDB 的内存、线程和临时文件预算。多租户模式下，DuckDB 三项未配置时分别使用全局 512 MiB、4 线程、4096 MiB，再按租户数均分。DuckDB 内存参数约束引擎缓冲管理器，进程 RSS 还含其他分配，部署容器仍需独立限制。

Quack 支持单租户试点，通过 `MINI_STORAGE_BACKEND`、`MINI_QUACK_URI`、扩展目录和独立 Quack 凭据选用。多租户需要独立库的当前实现会拒绝共用同一 Quack 后端启动。

### 上报、查询与管理鉴权

7072 从 `MINI_TENANT_CONFIG` 加载租户与具名凭据。每个租户至少各有一份上报、查询、管理凭据，同一角色可有多个具名凭据。ID 由小写字母起首，可含数字和连字符，最多 48 字符。令牌在全部租户中唯一，使用 32–128 位 URL 安全随机字符。JSON 与令牌文件在 Unix 上应为 `0600`，令牌路径可以相对于 JSON 文件。示例为一个租户，增加租户时追加独立的数组元素和凭据。

```json
{
  "tenants": [{
    "id": "default",
    "credentials": [
      {"id": "order-probe", "role": "ingest", "tokenFile": "default-ingest.token"},
      {"id": "oncall-alice", "role": "query", "tokenFile": "alice-query.token"},
      {"id": "operator-bob", "role": "admin", "tokenFile": "bob-admin.token"}
    ]
  }]
}
```

| 角色 | 所属租户内的权限 |
|---|---|
| `ingest` | `POST /v1/*` |
| `query` | 控制台与只读 `GET /api/*` |
| `admin` | 只读查询及告警变更、评估和数据清理 |

探针与 API 客户端发送 `Authorization: Bearer <token>`。Java 探针可用 `agent.conf` 的 `collector.token.file`，相对路径以 agent 目录为准。三种探针均支持 `MINI_INGEST_TOKEN_FILE`，两个日志脚本也支持 `--token-file`。缺少或无效凭据返回 401，有效令牌权限不足返回 403。采集脚本在上述错误时退出并保留已确认游标，更新配置后重新启动。令牌从文件读入后生效，轮换时重启相应进程。

控制台使用查询或管理令牌登录，换取 1 小时的 Secure、HttpOnly、SameSite=Strict 会话。路由以 Bearer 或会话绑定的租户为准，URL、请求头和数据正文不参与租户选择。自定义回环测试端口可沿用旧的三文件配置，供离线工具和旧协议回归使用。

### 审计日志

默认路径为数据目录中的 `audit.jsonl`，也可用 `MINI_AUDIT_LOG` 指向单独的受保护、持久卷。审计记录登录与退出结果、API 查询、管理请求及权限拒绝，包含时间、关联请求 ID、所属租户、凭据 ID、角色、路由模板、方法与状态。客户端可用响应头 `X-APM-Request-ID` 关联。记录使用路由模板并省略令牌、Cookie、查询参数、日志正文和响应。

管理操作在执行前同步落盘意图，完成后按相同请求 ID 同步落盘结果。进程中断时保留意图，可据此复查是否已提交。查询在返回前追加到文件，数据库写入与审计文件各自独立，突发断电可能丢失尚未刷盘的查询尾部。审计故障会拒绝新的登录、查询和管理操作。部署时监控容量，通过进程管理器轮换并向独立审计存储发送日志。该本地文件的访问和保留由宿主机管理。

集中归档由独立进程流式读取已完整写入的审计行。对每个连续字节段计算 SHA-256，写入前一段的摘要和当前段字节范围。使用带版本控制和 Object Lock 的独立 S3 桶。每次提交使用条件创建并为版本设置 COMPLIANCE 保留期。核实版本 ID、锁定模式、保留截止时间、摘要和长度后再推进游标。远端失败时保留待确认段并重试。可用 `--verify-only` 从首段检查到已确认的游标和版本。 [S3 Object Lock](https://docs.aws.amazon.com/AmazonS3/latest/userguide/object-lock.html)

```bash
python3 scripts/archive-audit-s3.py --source data/collector-rust/audit.jsonl \
  --state-dir /var/lib/mini-apm-audit/state --stream apm-prod-01-generation-01 \
  --bucket apm-audit-archive --owner 123456789012 --region ap-southeast-1 \
  --profile apm-audit-writer --retention-days 365
```

为归档身份配置目标桶读取版本及锁状态、指定前缀的条件写入、查询对象元数据和保留权，禁止删除对象或版本、缩短保留期及改变桶策略。若对象使用 KMS 加密，为读取校验和配置所需的 KMS 权限。审计读取身份与 Collector 运行账号分开。审计源文件轮换前先确认旧流已归档，再为新物理文件使用新流 ID 和游标目录。远端保留覆盖已确认的版本，本地待归档数据仍依赖受保护卷和归档延迟监控。

对照压测共用此前的压测脚本。省略 `--collector-bin` 会运行 Java Collector，改用 `--backend embedded` 会运行单进程内嵌组。四组按顺序执行，各自使用临时文件和端口。Quack 组复用同一个独立 DuckDB 启动器，使两种 Collector 的存储端配置一致。

```bash
python3 scripts/benchmark-quack.py --extensions "$MINI_QUACK_EXTENSION_DIR" \
  --collector-bin collector-rust/target/release/mini-apm-collector --requests 10000 --workers 16
```

双租户持续测试使用独立 HTTPS 端口、一次性证书和令牌。脚本用重复 Trace、Span 和事件 ID 验证租户隔离，验证跨租户管理和审计，再记录 RSS、队列峰值和业务 P95。用 `--seconds 0` 可仅执行隔离与审计检查。

```bash
python3 scripts/benchmark-tenants.py \
  --binary collector-rust/target/release/mini-apm-collector \
  --output /tmp/mini-apm-tenant-run --seconds 600 --writers 16 --readers 4
```

持续 24 小时且在中点换证的本地验收使用 `benchmark-rotation-soak.py`。它在独立端口和数据库使用同一版 Collector，默认每租户 12 条链路/秒。轮换窗口会同时记录保持连接的上报、新连接查询及证书指纹。进度写入 `progress.json`，完成后写入 `result.json`。指定 `--completion-script` 可在负载结束后启动实际应用的错误关联复验。生产证书和外部归档的验收使用实际域名及目标桶独立开展。

```bash
python3 scripts/benchmark-rotation-soak.py \
  --binary collector-rust/target/release/mini-apm-collector \
  --output logs/tenant-soak --seconds 86400 --rotate-after 43200
```

### OTLP/HTTP 接入

给 Rust Collector 设置 `MINI_OTLP_PORT=4318` 可在同一进程开启独立的 HTTPS 接收端口。OTLP 端口需要已配置的 TLS 证书和鉴权，沿用原实例的租户和存储配置。用所属租户的上报凭据发送 Bearer 请求。控制台和既有探针入口继续使用 Collector 主端口。

| OTLP/HTTP 路由 | 当前映射 |
|---|---|
| `POST /v1/traces` | 写入 Span 父子关系、状态及异常事件。HTTP 状态兼容 `http.response.status_code` 和早期 `http.status_code` |
| `POST /v1/logs` | 携带 Trace ID、Span ID、时间的 HTTP 访问日志或 ERROR、FATAL 应用日志。HTTP 访问日志需包含方法、路径和状态码 |
| `POST /v1/metrics` | Gauge、Sum、显式 Histogram，保留单位、聚合时间性和桶。使用主端口的 `GET /api/metrics?service=…&instance=…` 查询 |

支持 `application/x-protobuf`、`application/json` 和标准 gzip。兼容 `http.request.method`、`url.path` 以及旧语义字段。请求日志路径剔除查询参数与片段。结构化应用错误在写入前执行脱敏。缺失 ID 或时间、未关联的一般日志及不具备投影条件的记录会出现在 OTLP 的部分拒绝计数里。单请求最多 4,096 条记录并沿用 Collector 的解压和队列字节上限。 [OTLP 规范](https://opentelemetry.io/docs/specs/otlp/)

复验使用 Python OpenTelemetry SDK。将 `opentelemetry-exporter-otlp-proto-http` 装入测试虚拟环境后执行以下命令。脚本启动独立数据库和本地测试 CA，验证两种编码、旧协议、租户隔离及真实 HTTP 500。

```bash
python3 scripts/check-otlp.py \
  --binary collector-rust/target/release/mini-apm-collector \
  --output /tmp/mini-apm-otlp-check --otlp-port 4318
```


### 从 Java 上报 JVM 与 HTTP 指标

给官方 OpenTelemetry Java Agent 配置以下环境变量，并在应用启动命令中加入 `-javaagent:/path/to/opentelemetry-javaagent.jar`。为每个在运行的实例填写实际且在租户内唯一的 `service.instance.id`。应用所用运行时和 HTTP 框架需要在 Java Agent 的插桩列表里。 [OpenTelemetry Java Agent](https://opentelemetry.io/docs/zero-code/java/agent/)

```bash
export OTEL_SERVICE_NAME=order-service
export OTEL_RESOURCE_ATTRIBUTES=service.instance.id=order-01
export OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf
export OTEL_EXPORTER_OTLP_METRICS_ENDPOINT=https://apm.example.internal:4318/v1/metrics
export OTEL_EXPORTER_OTLP_CERTIFICATE=/path/to/trusted-ca.pem
export OTEL_EXPORTER_OTLP_METRICS_HEADERS="Authorization=Bearer%20$(cat "$MINI_OTLP_INGEST_TOKEN_FILE")"
export OTEL_EXPORTER_OTLP_COMPRESSION=gzip
export OTEL_METRICS_EXPORTER=otlp
export OTEL_TRACES_EXPORTER=none
export OTEL_LOGS_EXPORTER=none
export OTEL_SEMCONV_STABILITY_OPT_IN=http
```

指标支持至多 4,096 点/请求、64 个属性/点和 256 个显式桶边界。凭据、请求头和原始 URL 等维度被剔除，数组属性、非有限数、ExponentialHistogram、Summary 与缺值点按部分拒绝处理。实例使用原有指标页的服务和实例选择器。HTTP 的 P95 显示桶上界，途径无穷大桶时留空。发送端通常使用 OTLP/HTTP Protobuf。gRPC 上报待实现。 [JVM 指标语义](https://opentelemetry.io/docs/specs/semconv/runtime/jvm-metrics/) · [HTTP 指标语义](https://opentelemetry.io/docs/specs/semconv/http/http-metrics/)

在两个租户间均分 `MINI_HTTP_WORKERS`。该 Rust 配置分别限制每个租户同时解压解析的上报和并行发起的查询。解码槽位都在使用时，每租户最多再接纳与槽位数相等的等待请求。等待上限为 100 ms，获得槽位后才读取和解压请求体。等待席位满或超时返回 503 和 `Retry-After: 1`。状态接口的 `decode` 给出每租户槽位数 capacity、正在解码或读取的请求数 active、当前等待数 waiting、累计进入等待数 waited、因准入失败的累计拒绝数 rejected。同时检查上报的 `storageUnavailable` 和写队列的深度、占用字节和拒绝写入，判断限流发生的阶段。上调配置会增加最大并发解码内存，应按请求体上限及总预算设置。以下命令使用测试 CA 和独立数据库。

```bash
python3 scripts/check-otlp-metrics.py \
  --binary collector-rust/target/release/mini-apm-collector \
  --java-agent /path/to/opentelemetry-javaagent.jar \
  --output /tmp/mini-apm-otlp-metrics --keep

python3 scripts/benchmark-otlp-mixed.py \
  --binary collector-rust/target/release/mini-apm-collector \
  --output logs/otlp-mixed-test --seconds 120 --concurrency 16 --http-workers 16 --batch 16
```

## Java 异常采集片段

试点 Java 配置片段可放在探针目录的 `agent.conf`。采样保持全量用于核实请求口径，正式规模需要依据采集成本和采样前指标能力选择。

```properties
environment=production
collector.url=https://apm.example.internal
sampling.rate=1.0
slow.threshold.ms=800
flush.interval.ms=2000
metric.interval.ms=10000
batch.size=200
queue.capacity=8192
error.capture.messages=false
log.level=info
```

`error.capture.messages=false` 保留异常类名、调用帧、cause 链以及关联的 traceId/spanId，同时省略异常及 cause 的自由文本。现有配置的缺省值为 `true`，保留原展示语义。每个 cause 最多收集 24 帧，最多 4 层，全文上限 4096 字符。业务 logger 的正文、HTTP 路径和 SQL span 字段属于其他采集面。对有敏感参数的服务应在试点前核对现有 URL/SQL 采集策略。Java 可用 `pointcut.jdbc=false` 关闭 JDBC 增强。Node.js/Python 的异常消息策略需要另行评估。

通过 `GET /api/traces/<traceId>` 取对应 span 的 `tags.error`、`tags.error.type`、`tags.error.stack`。这批数据来自探针捕获的异常，适合与应用日志系统中的 traceId 联查。普通 logger 产生的日志流还需独立的日志接入。

Spring Boot 内嵌 Tomcat 可直接在访问日志中读取探针设置的请求属性。下面的模式记录最终 HTTP 状态、路径、Trace ID 和 Span ID。请求体和查询参数保留在日志之外。

```properties
server.tomcat.accesslog.enabled=true
server.tomcat.accesslog.pattern=%t %m %U %s traceId=%{mini.apm.trace_id}r spanId=%{mini.apm.span_id}r
```

### 将 Tomcat 请求日志接入 7072

Rust Collector 的链路详情可以显示所选 HTTP 入口 Span 的请求日志。使用上面的 Tomcat 日志格式，并配置固定文件名供本机采集进程跟踪。

```properties
server.tomcat.accesslog.rotate=false
server.tomcat.accesslog.prefix=request
server.tomcat.accesslog.suffix=.log
server.tomcat.accesslog.buffered=false
```

从 `mini-apm/` 运行采集脚本。提供实际的访问日志路径和专用于该文件的游标路径。传入 `--follow` 持续读取，省略时导入当前完整日志行后退出。

```bash
python3 scripts/ship-tomcat-access.py /path/to/tomcat/request.log \
  --collector https://127.0.0.1:7072 --token-file /run/secrets/mini_apm_ingest \
  --checkpoint /path/to/cursor.json --follow
```

每批最多 128 条日志。Collector 持久化后才返回 HTTP 200，采集脚本收到确认后更新游标。重复发送同一条记录会按已存字段去重。脚本跳过无有效 Trace ID、Span ID 的日志。同步核对可访问 `GET /api/traces/<traceId>/spans/<spanId>/request-logs`，按匹配的 ID 对最多返回最新 50 条日志。`/api/system/status` 的 `counts.requestLogs` 是已接收记录数。配置留存清理时，请求日志按记录时间和链路一起清理。

### 将应用 ERROR 日志接入 7072

为 Java 探针开启同步 Servlet 的日志关联。探针在应用调用期间给 SLF4J MDC 设置 `mini.apm.trace_id` 和 `mini.apm.span_id`，退出时恢复原值。未启用此配置的探针维持原有日志上下文。

```properties
log.correlation.enabled=true
```

Spring Boot 3.4 应用将文件日志输出为 Logstash JSON。该格式会把 MDC 字段写入日志事件。 [Spring Boot 结构化日志](https://docs.spring.io/spring-boot/3.4/reference/features/logging.html#features.logging.structured)

```properties
logging.file.name=/path/to/application.jsonl
logging.structured.format.file=logstash
```

从 `mini-apm/` 运行采集脚本。重复传入 `--logger-prefix` 可覆盖多个应用包名前缀。给访问日志和应用日志分别指定文件及游标。

```bash
python3 scripts/ship-application-errors.py /path/to/application.jsonl \
  --logger-prefix demo.order. --collector https://127.0.0.1:7072 \
  --token-file /run/secrets/mini_apm_ingest --checkpoint /path/to/application.cursor.json --follow
```

读取端只投递匹配应用包名且带两种关联 ID 的 ERROR 事件，每批最多 32 条。消息接收上限 8 KiB。Collector 在进入写队列前重建字段白名单，检查结构化 JSON 消息中的字段及自由文本，掩码密码、令牌、Authorization、Cookie、带凭据 URL、邮件地址、常见中国手机号和身份证号等已识别格式，再按 UTF-8 边界将消息截至 2 KiB。历史记录读取时也应用这组规则，原数据库记录和 WAL 由原有留存策略管理。关联 ID、事件 ID、时间和级别保留。异常堆栈仍来自探针。采集进程提交确认后保存游标，重发以事件 ID 去重。查看 `GET /api/traces/<traceId>/spans/<spanId>/application-errors` 核对最新 50 条，查看 `counts.applicationErrors` 核对记录数。已配置的留存清理同时适用于应用 ERROR 日志。

本轮接入覆盖同步 Servlet 请求。自建线程、异步 Servlet 和消息消费的上下文传递需要独立适配。应用本地日志和自定义敏感字段仍需应用侧配置。生产规模需再核对 Collector 容量、磁盘留存和两类日志的延迟。

本机 Java 演示 HTTP 500 的实际采集节选。验证时异常正文中放入了测试标记，开启无正文模式后，标记没有进入上报的异常字段。

```text
traceId=2563bf897d1f5f200fcb513c4611c904 spanId=8a49eef9bcd3f4df service=demo-order
error=ServletException
error.type=jakarta.servlet.ServletException
jakarta.servlet.ServletException
    at org.springframework.web.servlet.FrameworkServlet.processRequest(FrameworkServlet.java:1022)
Caused by: java.lang.IllegalStateException
    at demo.order.OrderController.order(OrderController.java:41)
```

收集端拒绝日志只记录类别、状态、原因码和累计次数。日志聚合可以提取 `ingest_rejected`，完整拒绝数量读状态 API。首次及每 100 次输出摘要，避免非法或超限流量刷屏。

```text
[mini-collector] ingest_rejected type=EVENTS status=400 reason=invalid_payload total=1
[mini-collector] ingest_rejected type=EVENTS status=413 reason=decoded_size_limit total=1
```


### 大数据量查询压测

Rust 内嵌 DuckDB 的 `MINI_QUERY_CONNECTIONS` 按租户设置，默认 2，允许 1 至 8，实际取值受该租户的 HTTP 查询配额限制。多个连接共享该租户的 DuckDB 实例和引擎内存预算。查询配额已满时返回 503。Quack 使用一个读会话和独立写会话。大响应的编码和网络缓冲也占用进程内存，调高读连接数前可使用下面的整天窗口测试对照 RSS。

从 `mini-apm/` 运行，指定新的夹具文件与测试输出目录。生成器写入 15 万条跨服务链路、120 万个 Span 及 24 小时的 207,360 个指标点。脚本复制已关闭的夹具数据库，在本机独立端口并发查询并持续写事件，分别报告各接口 P95、混合与全天窗口吞吐、各类响应字节数、采样 RSS 峰值和写队列。对同一份夹具运行另一个版本时，添加 `--reference <基线目录>/result.json` 会在计时前逐项核对响应 SHA-256，并报告有差异的查询。

```bash
work=$(mktemp -d)
java --class-path 'collector/target/lib/*' scripts/fixtures/QueryLoadSeed.java "$work/fixture.duckdb" collector-rust/src/schema.sql
python3 scripts/benchmark-query-load.py --binary collector-rust/target/release/mini-apm-collector \
  --fixture "$work/fixture.duckdb" --output "$work/mixed" --clients 32 --repeats 200
python3 scripts/benchmark-query-load.py --binary collector-rust/target/release/mini-apm-collector \
  --fixture "$work/fixture.duckdb" --output "$work/wide" --clients 32 --repeats 25 --wide-clients 32 --wide-requests 64
```
