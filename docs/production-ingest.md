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
| `MINI_WRITE_FLUSH_MS` | 10 | 从首任务入队开始计算的合批等待上限。内嵌模式首项已含多个遥测项或至少 16 条日志时，小预算自动分层通常最多等 5 ms，多分片归档且启用后台检查点时等待首个相邻请求最多 10 ms，其他配置最多等 2 ms |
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

若要把可执行文件和运行库一起迁移，在新的 shell 中使用下面的离线打包方式。不要沿用上例指向构建目录的 RUSTFLAGS。脚本只接受新目录，运行时从可执行文件所在目录加载 macOS 的 `libduckdb.dylib` 或 Linux 的 `libduckdb.so`。请使用与目标系统及架构匹配的 DuckDB v2.0.1 发布库，限制目录写入权限。部署时整体复制，另行配置证书、租户和持久化数据路径。构建与运行均无需依赖临时目录中的库。

```bash
DUCKDB_LIB_DIR=/absolute/path/to/duckdb-shared-libs bash scripts/package-rust.sh dist/collector-local
(cd dist/collector-local && shasum -a 256 -c SHA256SUMS)  # Linux 也可使用 sha256sum -c SHA256SUMS
# 配置上述 TLS 和租户环境变量后执行
dist/collector-local/mini-apm-collector 7072 data/collector-rust
```

7072 默认监听 `127.0.0.1:7072`，在进程内终止 TLS，要求证书链和私钥，握手超时 5 秒。为客户端实际使用的 DNS 名称或 IP 签发证书，将签发 CA 配置到客户端信任链。Java 可给探针所在 JVM 配置 `javax.net.ssl.trustStore`，Node.js 可设 `NODE_EXTRA_CA_CERTS`，Python 探针和日志脚本可设 `MINI_COLLECTOR_CA_FILE`，日志脚本也支持 `--ca-file`。部署私钥和租户配置文件时仅授权给 Collector 运行账号。固定文件模式下，证书和凭据更新后依序重启进程。

离线包包含收集端、配套 DuckDB 动态库、项目 LICENSE、停机备份脚本和 SHA256SUMS。下文的 `python3 scripts/collector-snapshot.py` 在包内改为 `python3 collector-snapshot.py`。构建机和目标机应分别核对来自可信交付渠道的校验清单。

### 磁盘保护和就绪检查

Rust 内嵌模式在 Linux 和 macOS 上默认检查数据文件与托管归档目录的可用空间。用 `MINI_DATA_MIN_FREE_MIB` 和 `MINI_ARCHIVE_MIN_FREE_MIB` 分别设置门槛，单位为 MiB，默认均为 512，0 表示关闭对应检查。按写入峰值、最大归档分区、WAL、临时文件和运维响应时间预留空间。两个目录共用卷时可提高归档门槛，让归档先暂停。请单独监控审计卷、外部归档和 Quack 存储机。

配置好 TLS 和租户查询凭据后，负载均衡器可按租户轮询 `GET /api/system/ready`。下例中的凭据文件仅供运行账号读取，第一行是 `Authorization: Bearer <查询令牌>`。所有正常鉴权的就绪请求沿用查询审计，按需设置探测频率。

```bash
curl --fail --cacert "$CA_FILE" --header "@$QUERY_HEADER_FILE" "$BASE/api/system/ready"
curl --fail --cacert "$CA_FILE" --header "@$QUERY_HEADER_FILE" "$BASE/api/system/status?light=true" | jq .diskGuard
```

| 现象 | 行为与处置 |
| --- | --- |
| 就绪返回 200 | 租户写线程存活且数据盘检查允许上报。另行核对队列、最近写入、查询与远程连接。 |
| 就绪返回 503 | 检查审计可用性、`writerRunning` 和 `data.reason`。避免使用此接口触发容器反复重启。 |
| `reason=low` | 可用空间低于 `minBytes`。扩容或处理经确认可释放的空间，达到 `resumeBytes` 后自动恢复。不要删除 WAL、数据库、审计记录或已发布的分片。 |
| `unavailable` 或 `stale` | 核查挂载点、原目录及数据文件身份、权限和 I/O 延迟。采样间隔约 2 秒，样本满 10 秒过期。 |
| `rejectedRequests` 增长 | 数据盘保护拒绝新遥测，客户端收到 503 和 `Retry-After: 1`。保留原 ID 并使用有界重试。该请求还计入 `ingest.storageUnavailable`。 |
| `deferredTierTicks` 增长 | 任一盘受限都会暂停新托管归档及该轮过期清理。检查 `archive.reason`，观察热表增长、恢复后的 `logTiering.movedRows` 和失败计数。 |

采样不锁定空间，启动迁移、已入队的写入、已开始的归档和其他进程仍能消耗容量。遇到真实磁盘错误，应先保留数据库和 WAL，核实最近确认的批次，恢复后再从持久化副本验证。两个独立 HTTPS 演练使用新目录，不需要填满磁盘。

```bash
python3 scripts/check-disk-guard.py --binary "$bin" --output "$out/guard"
python3 scripts/check-collector-snapshot.py --binary "$bin" --output "$out/recovery"
```

### 离线备份和恢复

适用于 Linux 或 macOS 的本机内嵌 DuckDB 和托管归档，使用 Python 3.9+ 标准库。先停止上报、停止服务管理器自动拉起和其他目录写入者，向收集端发送 TERM 并等待进程完全退出。核对数据目录、归档根目录和预期租户，确认它们属于同一部署。只使用受信任的本机目录，输出父目录应已存在，并有足够容量和访问限制。

```bash
python3 scripts/collector-snapshot.py backup --data "$DATA" --archive-root "$COLD" --output "$BACKUP"
# 将上一步输出中的 digest 独立存入变更记录，恢复时从该记录读取 DIGEST
python3 scripts/collector-snapshot.py verify --snapshot "$BACKUP/snapshot" --digest "$DIGEST"
python3 scripts/collector-snapshot.py restore --snapshot "$BACKUP/snapshot" --digest "$DIGEST" --output "$RESTORE"
```

- 只有完全未使用冷存储的部署才用 `--hot-only` 替换 `--archive-root "$COLD"`。托管模式要求每个发现的租户都有清单。检查输出的 `tenants`、`managed` 和文件数。脚本无法识别错误配对但租户 ID 一致的两个源目录。
- 运行库锁冲突、遗留 WAL、软链接、硬链接、缺片或校验不一致均中止。异常退出过的库应先在完整副本上恢复并正常关库。每次使用全新输出目录，失败残留的 `.partial` 不可用于恢复。保留原件，单独保护快照、摘要和异机副本。
- 恢复到 `$RESTORE/snapshot/data` 和 `$RESTORE/snapshot/archive`。在隔离端口上使用配套版本、正确租户配置和新审计路径，核对就绪、冷热日志、链路与告警。复验期间先关闭自动过期，使用原有热窗口。启动会改变恢复副本，后续校验使用保存的原快照。
- 另行备份租户配置、令牌、证书、审计文件及集中归档断点。这些文件不随数据快照复制。校验摘要用于发现内容变化，需配合独立可信的摘要记录、访问控制和加密。在线备份、跨机自动切换、Quack 和外部只读归档不在此脚本范围内。

### 告警队列与写入耗时

Rust 内嵌模式每租户默认增加一个连接，供自动和人工评估、规则编辑与删除、事件确认和静默管理串行使用。设置 `MINI_ALERT_QUEUE_CAPACITY=8` 表示最多同时执行 1 项、等待 8 项，等待数可设为 1 至 256。它不改变遥测队列容量，也不增加 DuckDB 的内存预算。告警和上报仍会竞争 CPU、内存和磁盘。内存紧张或查询延迟上升时可设为 0，重启后回到共用写队列。Quack 固定共用写队列。

人工评估需要包含刚上报的数据时，先等待上报成功响应。评估只看事务开始时已提交的样本。独立队列满或超过 `MINI_WRITE_TIMEOUT_MS` 时，管理请求返回 503 和 `Retry-After: 1`。等待连接时超时的任务会取消，已派发的事务仍可能提交，重试修改前先查规则、事件或静默状态。后台评估共用这些席位，繁忙时可能跳过当轮。

在「系统与存储」刷新，或按租户读取 `GET /api/system/status`。计数与峰值从本次进程启动开始统计。只轮询队列时建议使用 `GET /api/system/status?light=true`，沿用查询鉴权与审计，省去读取 DuckDB 和文件大小。此响应省略 `counts`、`fileSizeBytes`、`walSizeBytes`，不能用于判定数据库可读性。未设置该参数或传入 `false` 时保留完整查询。

内嵌模式启动时核对链路与节点表主键。键定义符合预期时，写线程优先直接追加两表。任一表追加失败则先回滚整批，再用原有临时表路径检查重复内容。完全一致的重传返回成功，内容冲突整批失败。确认提交前不会提前返回成功。旧库缺少主键和 Quack 不使用直接追加路径。

- `traceAppendBatches` 记录包含链路且直接追加成功提交的批数。`traceFallbackBatches` 记录追加失败后回到完整冲突检查的批数，包含正常重传和最终失败的批次。`rolledBackBatches` 仍统计最终失败的逻辑批次。

- `telemetryBatches` 记录提交成功的遥测批次数。`telemetryTiming` 的 `lastWaitUs`、`maxWaitUs` 从批内首个请求入队计至开始执行，包含合批等待。`lastRunUs`、`maxRunUs` 计到事务提交或回滚，单位都是微秒。排队时间和执行时间分别更新，各自的最大值可能来自不同批次。
- `alertExecution.mode=isolated` 时，同名耗时字段对应单次告警操作。`pending` 和 `pendingPeak` 含正在执行的任务，上限为 `waitCapacity + 1`。`committed`、`failed` 反映事务结果，`rejected` 为席位耗尽次数，`timedOut` 为调用超时次数，超时与事务结果可能重叠。
- 原有 `totalWrites`、`failedWrites`、`rejectedWrites` 等统计原写队列，包含清理，独立队列单列。`mode=shared` 时告警操作也计入原写队列，页面仅显示遥测批次耗时和共用队列计数。

### 分阶段定位超时

用租户的只读凭据查询 `GET /api/system/status?light=true`。Rust 的完整状态也返回相同字段。新版双租户压测把这些统计放在 `tenants.<租户>.storage`，持续换证测试放在 `queues.<租户>`。

| `storageTiming` 字段 | 起止范围 |
| --- | --- |
| `writeRows` | 遥测事务开始后处理数据行，包含直接追加或临时表检查。回退重试会再计一次 |
| `commit` | 每次实际执行 COMMIT 的耗时，包含返回错误的尝试 |
| `checkpoint` | 后台普通 CHECKPOINT 尝试，包含同次设置调整，不含启动和自动检查点 |
| `queryWait` | 进入查询准入到阻塞任务开始，包含等待读连接和线程。未开始的查询不计入 |
| `queryRun` | 从读会话执行到生成响应，包含结果转换，不含 HTTP 传输 |
| `auditWait` | 审计记录入队到专用线程开始处理 |
| `auditWrite` | 每条记录所在批次的执行耗时，含按需同步。仅确定租户的请求计入租户审计耗时 |
| `auditAppend` | 实际的文件追加操作，每次最多合并 32 条同租户已就绪查询。合并后计数可低于 `auditWrite` |
| `auditSync` | 登录和管理等需同步的记录调用 `sync_data` 的耗时，管理意图同步成功后才执行操作 |

内嵌库的完整状态 `GET /api/system/status` 还返回 `writeStalls`。按租户为 `writeRows`、`commit`、`checkpoint` 各保留最近 64 条耗时至少 20 ms 的记录。每条只有结束时刻 `endMs`（Unix 毫秒）及耗时 `elapsedUs`（微秒）。记录随进程重启清空，轻量查询不会复制这三组样本。若对应阶段的 `over20ms` 大于样本数，早期记录已被覆盖。可用结束时刻减去耗时估算与慢写的重叠区间。仅靠重叠无法判定阻塞来源。

各阶段从进程启动起独立累计。`over20ms` 记录耗时达到 20 ms 的次数，`lastStallMs` 记录最近一次发生时间。用 `count` 看完成次数，`lastUs`、`maxUs` 看最近耗时和峰值（微秒），`maxAtMs` 看峰值结束时间。耗时达到 `slowThresholdUs`（1 秒）就累计到 `slowCount`。`lastSlowAtMs` 为最近一次慢操作结束时间。时间戳为 Unix 毫秒，0 表示暂无记录。阶段峰值可能来自不同请求，不能相加。轻量查询跳过数据库，仍等待自身审计确认，当前请求的审计耗时要到后续采样才能看到。

对照 `request-errors.jsonl` 的出错时间和前后采样的慢操作计数，先判断是等待还是执行。顶层 `committedWithoutReceiver` 按遥测请求计数，表示事务成功后收集端内部已无人接收写入结果。HTTP 发送途中也可能丢失响应，此时计数可为零。仍需按租户核对最终入库条数和客户端回执。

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

上报鉴权在读取和解压请求体之前执行。HTTP/1 请求被提前拒绝且请求体尚未读完时，Rust 服务端返回 `Connection: close`。客户端应使用新连接发送下一次请求。HTTP/2 响应不带此头。

探针与 API 客户端发送 `Authorization: Bearer <token>`。Java 探针可用 `agent.conf` 的 `collector.token.file`，相对路径以 agent 目录为准。三种探针均支持 `MINI_INGEST_TOKEN_FILE`，两个日志脚本也支持 `--token-file`。缺少或无效凭据返回 401，有效令牌权限不足返回 403。采集脚本在上述错误时退出并保留已确认游标，更新配置后重新启动。令牌从文件读入后生效，轮换时重启相应进程。

控制台使用查询或管理令牌登录，换取 1 小时的 Secure、HttpOnly、SameSite=Strict 会话。路由以 Bearer 或会话绑定的租户为准，URL、请求头和数据正文不参与租户选择。自定义回环测试端口可沿用旧的三文件配置，供离线工具和旧协议回归使用。

### 审计日志

默认路径为数据目录中的 `audit.jsonl`，也可用 `MINI_AUDIT_LOG` 指向单独的受保护、持久卷。审计记录登录与退出结果、API 查询、管理请求及权限拒绝，包含时间、关联请求 ID、所属租户、凭据 ID、角色、路由模板、方法与状态。客户端可用响应头 `X-APM-Request-ID` 关联。记录使用路由模板并省略令牌、Cookie、查询参数、日志正文和响应。

管理操作在执行前同步落盘意图，完成后按相同请求 ID 同步落盘结果。进程中断时保留意图，可据此复查是否已提交。查询在返回前追加到文件，数据库写入与审计文件各自独立，突发断电可能丢失尚未刷盘的查询尾部。审计故障会拒绝新的登录、查询和管理操作。部署时监控容量，通过进程管理器轮换并向独立审计存储发送日志。该本地文件的访问和保留由宿主机管理。

本地文件使用一个专用写线程，最多同时处理 128 个需要审计的请求，队列上限 128 条。超限时返回 503。客户端断开不撤回已入队的记录。文件写入或同步失败后，待确认请求失败，修复磁盘问题后需重启进程。各租户共用审计文件，慢盘仍可能同时拖慢多个租户。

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

轮询使用轻量状态接口，结束后用完整计数核对两个租户的数据。状态超时或非 200 响应写入 `status-errors.jsonl`，下一周期重新连接，不中止业务流。任何漏采都会使 `statusPassed=false` 且脚本最终返回非零。另看 `loadPassed`、换证窗口各流的响应、证书指纹和 `real500ExitCode`（若已配置收尾脚本）。异常退出时脚本尽量写入 `phase=failed`，遇到进程被强制终止仍需核对实际进程与最终回执。测试需要支持证书用途和地址校验的 OpenSSL，可用 `--openssl /path/to/openssl` 明确指定。

```bash
python3 scripts/benchmark-rotation-soak.py \
  --binary collector-rust/target/release/mini-apm-collector \
  --output logs/tenant-soak --seconds 86400 --rotate-after 43200
```

在运行压测的主机上执行 `python3 scripts/inspect-rotation-soak.py logs/tenant-soak`。只读进度和回执，POSIX 系统还检查本机压测进程和收集端 PID 是否存在。收尾阶段允许收集端已退出。未取得回执时返回 2 表示仍待确认，进程消失或超过 5 分钟且超过 3 个采样间隔无更新时返回 1。长查询、休眠或复制到其他主机可能影响判断，PID 也可能被复用。仅完整回执中负载、计数、状态及已配置的收尾检查均通过才返回 0。验收失败或文件不可读返回 1。脚本不会改写进度或续跑中断的任务。

长测中 `598` 表示上报请求收到了 200 但正文不符合预期，`599` 用于客户端通信异常。查看 `request-errors.jsonl` 的 `reason` 可区分实际 HTTP 响应、回执格式错误与通信异常类型。每租户每个流分别保存换证计划时刻前后 30 秒内、窗口外的前 8 条，累计计数及每流的 `lastError` 持续更新。只有模拟写入才带 `traceIndex`，对应该脚本生成的链路序号。日志不写入异常消息、URL、请求体或令牌。

`countDeltas` 按租户记录实际计数减去预期计数。预期值含预检和收到成功回执的条数，每条模拟链路有 8 个节点。正差可能来自提交后客户端未收到回执，负差需排查确认后数据缺失。任何差异都使 `countsPassed` 与 `loadPassed` 为 false。即使最终记录完整，出现通信异常仍无法通过零中断验收。计数差异不会阻止脚本继续核对另一租户和调用已配置的收尾脚本。`phase=finished` 只表示流程走完。

用下面的命令复现提交后回执丢失和查询连接中断。该测试使用模拟收尾回调，并检查验收结果确实判负。

```bash
python3 scripts/check-rotation-errors.py --binary collector-rust/target/release/mini-apm-collector \
  --output "$(mktemp -d)/rotation-errors" --openssl /path/to/openssl
```

## OTLP/HTTP 接入

给 Rust Collector 设置 `MINI_OTLP_PORT=4318` 可在同一进程开启独立的 HTTPS 接收端口。OTLP 端口需要已配置的 TLS 证书和鉴权，沿用原实例的租户和存储配置。用所属租户的上报凭据发送 Bearer 请求。控制台和既有探针入口继续使用 Collector 主端口。

| OTLP/HTTP 路由 | 当前映射 |
|---|---|
| `POST /v1/traces` | 写入 Span 父子关系、状态及异常事件。HTTP 状态兼容 `http.response.status_code` 和早期 `http.status_code` |
| `POST /v1/logs` | 支持 TRACE、DEBUG、INFO、WARN、ERROR、FATAL 应用日志。带关联 ID、方法、路径和状态码的记录优先投影为 HTTP 访问日志 |
| `POST /v1/metrics` | Gauge、Sum、显式 Histogram，保留单位、聚合时间性和桶。使用主端口的 `GET /api/metrics?service=…&instance=…` 查询 |

支持 `application/x-protobuf`、`application/json` 和标准 gzip。兼容 `http.request.method`、`url.path` 以及旧语义字段。请求日志路径剔除查询参数与片段。应用日志按级别号优先、文本回退解析。没有 Trace ID 和 Span ID 的应用日志按资源属性保留服务与实例，缺失的来源使用 unknown_service 和 unknown。只给一种 ID、缺失时间、无法解析级别或缺失正文等记录会计入部分拒绝。保留已关联 ERROR 的原有事件标识和存储路径。单请求最多 4,096 条记录并沿用 Collector 的解压和队列字节上限。 [OTLP 规范](https://opentelemetry.io/docs/specs/otlp/)

复验使用 Python OpenTelemetry SDK。将 `opentelemetry-exporter-otlp-proto-http` 装入测试虚拟环境后执行以下命令。脚本启动独立数据库和本地测试 CA，验证两种编码、旧协议、租户隔离及真实 HTTP 500。

```bash
python3 scripts/check-otlp.py \
  --binary collector-rust/target/release/mini-apm-collector \
  --output /tmp/mini-apm-otlp-check --otlp-port 4318
```


### 慢 SQL 与链路定位

1. Java 应用加载当前探针并指向 Rust Collector。或用 OTLP/HTTP SDK 发送数据库 `CLIENT` Span，设置 `db.system.name` 与 `db.query.text`。也识别 `db.system` 和 `db.statement`。优先在应用侧提供参数化模板，避免把敏感字面量传出业务进程。缺少模板时依次尝试操作名和 Span 名，只有操作名时只能按粗粒度统计。
2. 在 **总览大盘** 选择服务和时间范围，打开 **慢 SQL**。按 P95 展示前 12 组，显示已上报的调用数、错误数、平均和最大耗时。每组显示数据库类型与指纹前 10 位。`…` 表示隐藏的标识符，`?` 表示值、占位符或未识别的词法单元。排行榜不设固定慢查询门槛。
3. 点 **最慢链路** 定位具体 Span。点 **查看调用**，设置最短耗时（整数毫秒）或勾选 **只看错误**。列表复用当前总览时间窗，按耗时降序分页。浏览器后退保留已展开的筛选结果。展开明细时暂停总览定时刷新，收起后恢复。
4. 接收端在写队列前替换新 JDBC 与已识别 SQL Span 的名称和标签。驱动 URL、参数和 SQL 节点异常原文可能包含数据，所以该节点只保留结构、指纹、数据库类型、错误标记以及可用的行数、数据库实例别名或 Pod 身份。HTTP 异常与独立应用日志沿用各自的采集规则。此处理不清理其他字段、旧磁盘数据或 Java Collector。升级前 JDBC 记录在 Rust 慢 SQL 与详情中显示为 JDBC，按原名称摘要分组。跨版本重放相同 ID 且内容变化时仍受写入冲突检查。
5. 结构归类使用有长度限制的词法规则。Java 侧最多读取模板前 256 个字符，Rust 处理前 4096 个 UTF-8 字节。不同写法可能分组不同，长公共前缀、引用标识符或缺失模板可能合并。该视图反映应用侧 Span 耗时，不能据此推断数据库内部执行时间、执行计划或某台数据库主机。

#### 从 SQL 查看数据库指标

先按[基础设施配置](../mini-apm/deploy/infra/README.md)为每个目标启动独立采集器。示例中 PostgreSQL 采集器的 `MINI_INSTANCE` 设为 `orders-db`，MySQL 设为 `stock-db`。Java 探针的 `agent.conf` 添加以下映射，重启应用即可生效。

```properties
jdbc.target.orders-db=jdbc:postgresql://pg.internal:5432/orders
jdbc.target.stock-db=jdbc:mysql://mysql.internal:3306/stock
```

配置值使用单主机地址和数据库名，不含用户名、密码或查询串。主机名、端口写法、库名与应用 JDBC URL 去除 `?` 及后续选项后的文本完全相同。主机名和库名只接受 ASCII 字母、数字、点、下划线和连字符。没有映射、同一地址对应多个别名或反射读不到地址时，仍可查 SQL，但没有指标链接。映射描述应用配置的逻辑目标，不能识别代理背后的物理节点或运行中切换的库。

OTLP 可在数据库 `CLIENT` Span 显式设置 `mini_apm.db.instance`。仅使用不含敏感信息的实例别名，以字母或数字开头，最多 128 个 ASCII 字母、数字、点、下划线或连字符。同租户同类型的不同采集目标必须使用不同别名。

在 **慢 SQL → 查看调用** 或 **调用链 → SQL 节点 → 详情** 点击 **数据库指标**，查看调用开始前 5 分钟至结束后 5 分钟的指标。若无数据，检查租户、别名以及采集器是否覆盖该时段。浏览器后退可继续看之前筛选的调用。

#### 从数据库反查应用 SQL

在 **基础设施 → PostgreSQL 或 MySQL → 目标实例** 查询故障时段，点 **关联 SQL**。列表按该实例内的 P95 排序。可输入应用服务全名，点 **查看调用** 筛选错误和最短耗时，或点 **最慢链路** 查看调用上下文。浏览器后退保留筛选。展开后暂停自动刷新，收起后恢复。这里反映上报的应用调用，缺采样、地址映射或客户端 Span 时不能推断数据库没有流量。

API 使用租户的查询凭证。示例查询订单库最近一小时的 SQL 指纹，取返回的时间窗、目标、服务和指纹查询单次调用。

```text
GET /api/sql/groups?dbSystem=postgresql&dbInstance=orders-db&service=checkout
GET /api/sql/calls?dbSystem=postgresql&dbInstance=orders-db&service=checkout&fingerprint=<摘要>&fromMs=<开始>&toMs=<结束>
```

两种查询都可以用 `nextCursor` 作为下一页的 `cursor`，保留原有时间窗、目标和筛选。调用查询如省略两项目标参数，会像总览一样跨实例查询。仅传一项将返回 400。迟到数据可能影响排名，排查时可在目标时段结束后再复核。

#### 本地验证

在主工程中用上方 OTLP 测试环境运行。脚本启动临时双租户 HTTPS 收集端，执行带延迟的 SQLite 查询，再重放带不同参数的模拟 JDBC 片段。检查指纹、P95、游标、隔离和测试标记是否出现在响应中。

```bash
python3 scripts/check-slow-sql.py \
  --binary collector-rust/target/release/mini-apm-collector \
  --output /tmp/mini-apm-sql-check
```

真实 JDBC 验证需要先构建探针、demo-order 和 Rust Collector。本机需有 Docker 镜像 `postgres:16`、`mysql:8.4`、JDK 17+、两个驱动 JAR 及 otelcol-contrib。指定新的输出目录，保管好其中的测试证书和令牌。脚本仅使用本地镜像，启动临时回环端口、双租户 HTTPS 收集端和三个采集实例，结束时停止本轮进程及容器。示例环境变量均为本机文件路径。

```bash
python3 scripts/check-database-links.py \
  --binary collector-rust/target/release/mini-apm-collector \
  --contrib "$OTELCOL_CONTRIB" --pg-jar "$PG_JAR" --mysql-jar "$MYSQL_JAR" \
  --output /tmp/mini-apm-db-links
```

为上面的 `check-database-links.py` 命令追加 `--alerts` 并换用新目录，可验证[数据库连接数和运行线程峰值告警](../mini-apm/deploy/infra/README.md#database-alerts)。脚本在两个一次性数据库上各并发运行 4 个约 6 秒的等待查询，临时设置 2 秒采样和 1 分钟规则窗口，核对触发值、跨库与租户隔离、确认后去重、自动恢复及 SQL 反查。结果写入 `alerts.json`。测试阈值仅为复现故障。

### HikariCP 连接池监控

如果 HTTP 很慢但 SQL 很快，先看应用是否在等连接。将以下配置写入新版 Java 探针目录的 `agent.conf`，重启应用并发起使用数据库的请求。默认关闭，先在一个实例对比开启前后的请求吞吐和 P95。无需 JMX 或新依赖。已实测 HikariCP 5.1.0。

```properties
pointcut.hikari=true
hikari.slow.ms=100
```

1. 在 **运行指标** 选择 Java 服务与实例，再选择连接池。页面显示最后一次采样的活跃数与上限、窗口内等待线程峰值、最长获取耗时、超时及失败次数。等待线程为定时采样，采样间隔内的短时排队可能看不到。
2. 在 Rust 控制台展开 **慢获取与失败请求**，可只看超时。点 Span ID 打开具体链路，对照获取连接和执行 SQL 的耗时。默认阈值 100 毫秒，最小 1 毫秒。失败不受慢阈值限制。每个父节点最多记录 32 次慢获取或失败。正常的快速获取仅计数。没有活动链路或链路未保留时也会有指标，列表条数可能少于统计值。
3. 在 Rust **告警中心** 新建「HikariCP 获取连接超时次数（按实例）」规则。例如窗口 1 分钟、条件 `> 0`。按服务和实例汇总所有池，未自动创建规则。事件详情打开原时间窗并优先选择超时最多的池。同一实例完全缺测时不自动恢复。仍有其他池上报时，规则只反映已收到的池。Java 收集端支持显示指标，不提供这项告警和请求列表。

| Java 指标名（标签 `pool`） | 统计口径 |
| --- | --- |
| `hikari.connections.active/idle/total/max/pending` | 依次为活跃、空闲、总连接、配置上限和等待线程。各值分开取样，瞬时值可能不满足相加关系。 |
| `hikari.acquire.calls/errors/timeouts` | 上次采样后已完成的获取次数、失败次数和超时次数。失败包含超时，超时按 `SQLTransientConnectionException` 或 `SQLTimeoutException` 判定。 |
| `hikari.acquire.max_us` | 同一区间的最长获取耗时，单位为微秒，没有获取完成时不发送。 |

每个 JVM 最多同时跟踪 16 个池，首次获取时注册。关闭或回收后在采样时释放名额，其他池下次获取时可补入。使用不含敏感信息的逻辑名，首字符为 ASCII 字母或数字，后续可含点、短横线和下划线，最多 64 位。不可读、无效或重复的名称使用临时名 `pool-N`。不采集连接串或凭据。连接获取节点不含异常消息，父请求和应用日志仍适用各自的采集策略。版本不匹配或反射受限时可能没有该池指标。采样前关闭池或指标批次丢失时区间计数可能不完整。

请求列表使用查询权限访问 `GET /api/pools/waits?service=pool-demo&instance=app-1&pool=orders&timeouts=true`。可传毫秒 `fromMs`、`toMs`，默认最近 1 小时，按获取结束时间筛选，按耗时降序。保持原条件并传回 `nextCursor` 作为 `cursor` 翻页。告警与面板按指标采样时间统计，窗口边缘的获取与采样可能属于不同窗口。

在 `mini-apm/` 完成 Java 演示服务、探针和 Rust release 构建后，使用能运行 `scripts/check-otlp.py` 的 Python 环境。每次使用新的输出目录。脚本在本机启动独立的双租户 HTTPS 收集端和 H2 示例，不需要外部数据库。

```bash
binary=collector-rust/target/release/mini-apm-collector
python3 scripts/check-hikari.py --binary "$binary" --output logs/pool-test --recovery
python3 scripts/check-hikari.py --binary "$binary" --output logs/pool-default --disabled
```

省略 `--recovery` 可跳过一分钟的告警恢复等待。`--disabled` 验证默认关闭时 JVM 指标和 JDBC 链路仍可用。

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

## Java 探针内存与断连验收

探针运行在业务 JVM 内。数据只进内存，不在应用侧装 DuckDB，也不写本地重放文件。更新探针目录的 `agent.conf` 后重启应用生效。已有配置文件在重新组装时保留，省略 `queue.bytes` 即使用自动预算。

| 设置 | 默认值 | 作用 |
|---|---:|---|
| `trace.max.spans` | 256 | 单个 Java 请求在本进程内最多记录的节点数，含根，限制到 1–1024 |
| `queue.capacity` | 8192 | 未完成的报文总数，限制到 1–65536 |
| `queue.bytes` | 0 | 自动上限为 JVM 最大堆的 1/32，限制到 256 KiB–8 MiB。正整数可调低该值，最低 64 KiB，单位为字节 |
| `trace.batch.wait.ms` | 0 | 确认收集端支持合批后，普通链路额外等候合批的最长毫秒数，范围 0–100，0 关闭等待 |
| `batch.size` | 200 | 每次最多取出的条数，取值 1–1000。设为 1 关闭链路合批 |

单个请求执行大量 SQL 时可以先试 `trace.max.spans=32`。达到上限后，新的 JDBC 调用不会再被探针读取 SQL 模板或分配节点。超过节点上限的 HTTP 出口也不再注入新 `traceparent`，跨服务链路可能不完整。设置为 1 时只记录根节点。不同并发请求各有独立的额度。

即使节点数未超限，长 SQL、URL 或错误栈也可能让 JSON 过大。探针会保留根节点和依次放得下的完整节点，在根标签 `mini_apm.spans.dropped` 记录因节点或字节上限省略的总数。`mini_apm.spans.limit` 是配置的节点上限。如果实际节点数少于该值，说明还触发了字节限制。已注入的出口若遭裁剪，下游可能找不到父节点。根本身超过单条上限或队列已满时仍可能丢失整条链路。

例如 `-Xmx128m` 时预算为 4 MiB，普通上报最多占用 3.5 MiB 和 7168 条。根 Span 出错或达到慢请求阈值的链路可继续使用剩余空间。单条报文还受 1 MiB 和实际字节预算限制。该上限覆盖待发及重试中的 JSON 正文字节，应用仍需为进行中的链路、临时对象、压缩、网络和 JVM 预留资源。大量并发错误也可能耗尽额度。

Java 探针首次逐条上报。Rust 内嵌模式成功接收链路后，用响应头 `X-Mini-Trace-Batch: 1` 声明支持合批。探针随后用同名请求头向 `/v1/traces` 投递 gzip 压缩的 JSON 数组。每批只合并相邻链路，最多 64 条、解压后最多 256 KiB。默认不额外等待凑批。若写事务太碎，可试用 `trace.batch.wait.ms=20` 并比较 CPU 与延迟。只在导出线程等待，首条进入队列即开始计时。达到批量阈值、队列占用到一半、有错误或慢链路、其他遥测或停机时会提前结束等待。若前一批尚在发送或重试，实际投递仍可能更晚。大链路仍可逐条发送。Java 收集端、Quack 和未透传该响应头的代理后方继续逐条上报。滚动升级时应保留请求与响应两侧的该头。

收集端在校验和 SQL 归一化后整批入队，任一项非法时整批拒绝。批量请求收到 400、404、413、415 或 422 后，本轮剩余报文逐条重发。遇到 503 或网络错误则复用相同压缩体重试。连续失败后丢弃该组并逐条探测恢复。冲突导致的事务回滚可能影响同批其他报文。状态接口的接收次数和写入任务数按请求统计，实际链路数以库中去重后的记录为准。

通过 `GET /api/metrics?service=<服务名>&instance=<实例名>` 查看以下 Java 指标。队列饱和时指标本身也可能送不出去，先看应用的 `logs/agent.log` 中的 `export drops` 汇总，恢复后比较相同进程的计数增量。

- `agent.trace.truncated`、`agent.trace.dropped.spans` 是进程启动后命中采样并在入队前发生截断的本地链路数、合计省略的节点数。未采样请求和 HikariCP 自身的每父节点 32 次限制不计入。投递结果另看下方导出指标。
- `agent.export.batched.traces` 是得到成功响应的合批链路条数，不含逐条发送。
- `agent.export.pending`、`agent.export.bytes` 统计采样时尚未完成的条数和字节数。已从队列取出且仍在发送的报文也在内。
- `agent.export.peak.bytes`、`agent.export.limit.bytes` 分别为启动以来的最高预留字节数和当前硬上限。
- `agent.export.dropped.capacity`、`agent.export.dropped.oversize`、`agent.export.dropped.send` 是进程启动以来因容量不足、单条过大和投递失败丢弃的累计报文数。它们包含多类上报，不能直接推算业务请求量。停机时最多等待导出线程 1.5 秒，关闭日志的 `pending` 单列仍未确认的报文。

在 `mini-apm/` 构建后，用带 `jcmd` 的 JDK 和 Python 3 在 macOS 或 Linux 运行以下测试。脚本仅启动自己的回环接收端和 128 MiB 堆的 demo-stock，写入新目录。默认 16 并发、1 万次请求，接收端至少 30 秒返回 503。定时结束后才主动 GC，比较保留堆时应使用相同 JDK 与负载。主动 GC 仅用于测试进程。

```bash
work=$(mktemp -d)
python3 scripts/check-agent-buffer.py --output "$work/current"
python3 scripts/check-agent-buffer.py --batch --output "$work/batch"
python3 scripts/check-trace-batch.py --binary collector-rust/target/release/mini-apm-collector --output "$work/tls"
# 可选，使用另行保留的旧版探针目录，仅测故障期间的占用
python3 scripts/check-agent-buffer.py --agent /path/to/previous-agent --baseline --output "$work/previous"
```

新版还会在故障期请求不存在的库存 ID，核对恢复后收到的 500、异常堆栈、队列归零和新的 JDBC 链路，再让接收端 6 秒不响应，验证应用退出。结果在各自的 `result.json`。单独测量探针对请求延迟的影响时，在两份隔离的演示应用中只给其中一份挂载探针。用 `java scripts/LoadGen.java http://127.0.0.1:8081/api/orders/1 10000 16 5000` 分别对各自端口发起请求。最后三个参数是正式次数、并发数和预热次数，预热非零时首行报告预热数据，末行报告正式结果。仅使用可重复写入的本地演示库，下单请求会扣减演示库存。

### Java HTTP 请求体与链路传播

Java 探针默认增强 JDK `HttpURLConnection` 的两个取流方法。调用方通过 `getOutputStream()` 打开请求体时，探针在连接前注入本次出口的 `traceparent`。后续读取响应时复用该出口。不会读取或缓存请求体。未读响应时，出口耗时记到本地请求结束，标记 `mini_apm.incomplete=true`，不填 HTTP 状态。设置 `pointcut.http-client=false` 可同时关闭两处增强。

适用于同线程同步请求。显式提前 `connect()` 可能使注入太晚。没有增强 `OutputStream.write()`，写入途中失败且未读取响应时可能只看到未完成标记。该实现不覆盖 `java.net.http.HttpClient`。达到节点上限后跳过的连接不会注入新的父 ID。多条已超限的连接交错操作时，省略计数可能包含重复的取流调用。

用已有 OTLP 验收环境及构建好的 Java 和 Rust 运行回环测试。脚本在临时 Spring Boot 中使用真实 POST、PUT、GET 和回显接口，经 HTTPS 上报并按 Trace ID 查询。

```bash
python3 scripts/check-http-write.py --binary collector-rust/target/release/mini-apm-collector \
  --output "$(mktemp -d)/write"
```

### 验证单请求节点上限

构建两端后，使用已满足 `scripts/check-otlp.py` 依赖的 Python 环境，准备好 OpenSSL 和 JDK。测试用独立的 HTTPS 收集端和 96 MiB 堆的 Spring Boot 进程。同一 Tomcat 线程依次测试恰好到上限、多一次调用、执行一万次 H2 查询后抛出 500、多字节 SQL 和后续小请求。通过查询 API 核对计数与父子关系。

```bash
work=$(mktemp -d)
binary=collector-rust/target/release/mini-apm-collector
python3 scripts/check-span-limit.py --binary "$binary" --output "$work/default"
python3 scripts/check-span-limit.py --binary "$binary" --output "$work/small" --limit 32
javac --release 17 -cp agent-core/target/agent-core.jar -d "$work" scripts/fixtures/TraceAllocationCheck.java
java -Xmx64m -cp "${work}:agent-core/target/agent-core.jar" mini.apm.agent.TraceAllocationCheck
```

最后两行可独立运行，要求 JDK 支持线程分配计数。它直接调用探针入口，采样率为零，测量调用线程分配的字节，不含字节码增强、真实 SQL 和网络开销。对照未设限的旧探针时使用旧的 `agent-core.jar` 并在类名后加 `--baseline`。

### 验证链路采样和业务开销

完成 Java 和 Rust 构建，确保 8082 空闲，其他端口自动选择。双租户批次校验需要 OpenSSL。下列测试各使用两个独立 demo-order 进程和同一演示库存应用，均只绑定回环地址。仅一个订单进程挂探针。先以 10% 采样率发出 200 次普通请求、5 次 500 和 3 次慢请求，再对两个进程各预热 15,000 次，按无探针、有探针、有探针、无探针的顺序交替三轮。每段预热 5,000 次，正式 10,000 次，16 并发。Rust 的 `MINI_WRITE_FLUSH_MS=0` 仅用于这个单探针对照。

```bash
work=$(mktemp -d)
python3 scripts/check-agent-overhead.py --output "$work/batch"
python3 scripts/check-agent-overhead.py --single --output "$work/single"
python3 scripts/check-agent-overhead.py --diagnostics --output "$work/diagnostics"
python3 scripts/check-agent-overhead.py --diagnostics --batch-wait-ms 20 --output "$work/linger"
```

诊断模式在每段外使用 `ps` 和 JVM GC 日志。订单、库存和收集端的 `cpuMs` 及应用 `gc` 包含 5,000 次预热，`collectorCpuThroughDrainMs` 还包含等指标、状态查询和排空期间的开销。`tracesAtLoadEnd` 是压测子进程退出后第一次查询时的链路增量，`tracesAfterDrain` 是观察到排空后的增量，`batchesAfterDrain` 含指标等其他遥测。诊断会引入额外查询，正式延迟复测应去掉 `--diagnostics`。

启用诊断时，每段在计时结束后保存一份 `plain-N.bin` 或 `probe-N.bin`，每条记录由两个大端有符号 64 位整数构成，分别为单调时钟起点与耗时，单位纳秒，不含 URL 和请求正文。每段 10,000 次正式请求，预热不写入该文件。`result.json` 每段的 `gcOverlap` 可用于区分尾延迟同时发生在哪个进程。

- `order`、`stock`、`load` 分别表示订单、库存和压测进程。`pauses` 为与正式窗口重叠的暂停数，`affected` 是时段与暂停相交的请求数，`tailAffected` 只统计最慢的 100 个请求。
- `anyAffected` 和 `tailAnyAffected` 跨进程去重。一条请求同时遇到多次暂停也只计一次。
- 同机 HotSpot 的 `timenanos` 与 `System.nanoTime()` 需共用时钟。按 GC 日志时间减去暂停耗时估算开始时间，可能存在日志写出偏差。时间重叠不证明 GC 引起了慢请求。统计不扣除暂停耗时，也不剔除任何慢样本。

比较各自 `result.json` 的六段 P99 中位数，`p99WithinTarget` 标记增幅是否小于 10%。脚本成功执行只表示已采集数据，请单独检查该标记。每个采集段结束后，`observedDrainSeconds` 记录等到新指标报告队列为空的耗时，包含 1 秒采集间隔和轮询延迟。保留堆用最后的 `*-heap.txt` 核对。业务请求耗时、遥测投递耗时、进程 RSS 和 Java 堆占用须分开解读。

单独观察探针同步代码路径时，可以用以下命令比较不同版本的 `agent-core.jar`。要求 JDK 支持当前线程 CPU 时间和分配计数。

```bash
work=$(mktemp -d)
jar=agent-core/target/agent-core.jar
javac --release 17 -cp "$jar" -d "$work" scripts/fixtures/{TraceHttpCost,ReflectReloadCheck}.java
java -Xmx64m -cp "$work:$jar" mini.apm.agent.TraceHttpCost
java -cp "$work:$jar" ReflectReloadCheck
```

`TraceHttpCost` 关闭普通采样，用模拟的 Tomcat 和 Servlet 入口、一次 SQL、一次 HTTP 出口与同连接重入核对父 ID。预热 20 万次，再取 7 组各 10 万次的中位数，包含断言开销，排除业务网络、数据库、序列化上报和 ASM 织入。它衡量单线程开销，实际业务 P99 仍以完整订单链路为准。`ReflectReloadCheck` 使用 64 个独立类加载器，检查同名请求类、属性访问异常、500、父 ID 及类卸载。

## Node.js Fetch 与 Python ASGI

### Node.js

在服务启动前加载探针。使用 Node.js 内置全局 `fetch` 的服务无需改写每个请求。在 `mini-apm/` 下运行，应用路径替换为实际入口。

```bash
MINI_SERVICE=gateway node -r "$PWD/node-agent/mininode.js" /path/to/server.js
```

探针只在存在原生 Fetch API 时启用这条路径。一次 HTTP(S) Fetch 对应一个出口，自动重定向合并计时。返回响应头时结束计时，保留原始响应流。支持 URL、字符串和 Request 输入，临时请求头中把已有的 `traceparent` 替换为本次 EXIT。请求取消和网络异常继续传给业务，未收到响应头时不填状态码。直接导入的 `undici.fetch`、其他 SDK 私有客户端、探针加载前保存的函数引用不在这条路径内。

### FastAPI 与其他 ASGI 3 服务

在应用最外层包一次中间件。这样框架异常处理器发送的实际 500 也能被记录。路由仍然注册在原应用上。以下为 `service.py` 示例，FastAPI 和 Uvicorn 由应用提供。

```python
from fastapi import FastAPI
from mini_python.asgi import TraceMiddleware

api = FastAPI()

@api.get("/orders/{order_id}")
async def order(order_id: int):
    return {"id": order_id}

app = TraceMiddleware(api)
```

```bash
MINI_SERVICE=orders PYTHONPATH="$PWD/python-agent${PYTHONPATH:+:$PYTHONPATH}" \
  python3 -m uvicorn service:app --host 127.0.0.1 --port 8090
```

只跟踪 HTTP。WebSocket 和 lifespan 直接透传。耗时覆盖 ASGI 应用调用，包含应用返回前等待的后台处理。仅在 `send` 成功后记录响应头状态。若异常发生在发头前，外侧服务器最终生成的状态码对中间件不可见。响应体或声明的尾部未发完时记录 `mini_apm.incomplete` 和错误标志。逃出应用的异常附类型和最后 32 帧函数名、行号，省略异常消息、绝对路径、源码及局部变量。框架内部消化的异常可能只有状态码。业务日志仍需独立配置脱敏。

使用标准库 `http.client` 或 `urllib` 时继续使用已有出口。Python 3.9+ 可用 `await asyncio.to_thread(...)` 在工作线程继承当前上下文。直接创建线程或使用没有复制上下文的执行器时不会自动关联。

### 可选 HTTPX 异步出口

已经使用 HTTPX 的应用可以在创建异步客户端时显式选择探针传输层。建议在应用生命周期内复用客户端并在退出时关闭。

```python
import httpx
from mini_python.httpx import AsyncHTTPTransport

async def fetch_order():
    async with httpx.AsyncClient(transport=AsyncHTTPTransport(), timeout=5) as client:
        return await client.get("http://127.0.0.1:8081/api/orders/1")
```

每次传输单独生成 EXIT，等待响应头，不消费响应流。原有 proxy、TLS、连接限制、重试和自定义路由需要按应用配置传入传输层，未经过该传输层的请求不会被它采集。该适配器无需全局替换 HTTPX，探针核心和 ASGI 中间件仍只使用 Python 标准库。

Fetch 出口、ASGI 入口、HTTPX 出口不采集查询串和请求体。路径本身仍可能包含业务标识。旧的 HTTP 探针仍可能记录查询串。新路径共用下节的节点上限、采样和队列预算。

### 本地复验

```bash
work=$(mktemp -d)
python3 scripts/check-async-probes.py --output "$work/lifecycle" --lifecycle-only
python3 scripts/check-async-probes.py --output "$work/async" --requests 1000
```

第一条仅需 Python 标准库。第二条还需要带内置 Fetch 的 Node.js，以及应用已有的 FastAPI、Uvicorn、HTTPX 和 Python 3.9+。脚本启动独立回环端口与测试接收器，16 并发，逐条核对两个并行出口收到的父 ID、流式响应、异常与取消行为。真实 HTTPS 收集端及 Java 服务的验收结果另见[实施进度](progress.md#448-nodejs-fetch-与-python-asgi)。

## 多语言探针队列与断连验收

Node.js 和 Python 只依赖标准库，以下变量按业务进程设置，重启应用生效。通过 `MINI_COLLECTOR` 配置收集端，`MINI_SERVICE` 指定服务名，HTTPS 和鉴权见[上报、查询与管理鉴权](#上报查询与管理鉴权)。Node.js 入口覆盖 `http.createServer` 的 listener，出口覆盖 `http/https.request` 和 `get`。Python 入口覆盖 `http.server.BaseHTTPRequestHandler`，出口覆盖 `http.client.HTTPConnection`。Node 内置 Fetch 和可选的 ASGI、HTTPX 支持见[异步接入示例](#nodejs-fetch-与-python-asgi)。

| 变量 | 默认值 | 作用 |
|---|---:|---|
| `MINI_QUEUE_CAPACITY` | 8192 | 待发和在途报文总数，范围 8–65536 |
| `MINI_QUEUE_BYTES` | 2097152 | 原始 UTF-8 正文字节上限，范围 64 KiB–8 MiB |
| `MINI_BATCH_SIZE` | 64 | 协商成功后单次最多发送 1–64 条相邻链路，设 1 关闭合批 |
| `MINI_TRACE_MAX_SPANS` | 256 | 单请求最多保留 1–1024 个节点，含根 |
| `MINI_SAMPLING_RATE` | 1 | 普通根节点的采样率，范围 0–1 |
| `MINI_SLOW_MS` | 800 | 根节点达到该毫秒数后跳过随机抽样，范围 1–3600000 |
| `MINI_FLUSH_MS` / `MINI_FLUSH_S` | 5000 / 5 | Node.js 毫秒 / Python 秒，仅控制指标周期，最短 100 ms，最长 1 小时 |

每个进程独立计费。按未压缩报文预留条数和字节，普通上报不能使用最后 1/8 的容量。根节点为错误或慢请求的链路可以使用预留部分。指标也可能因为队列已满丢失，恢复后查看同一进程 `agent.export.*` 和 `agent.trace.*` 累计值。截断时根标签记录 `mini_apm.spans.dropped` 和 `mini_apm.spans.limit`。单条上限是 1 MiB 和队列预算的较小值，合批为 256 KiB，单位均为解压后的字节。每个进程至多同时发送一个上报请求，重试使用相同的 gzip 正文。网络错误、429 和 5xx 最多尝试三次，重试前分别等待 200 和 400 ms，永久放弃后暂停 600 ms。合批收到 400、404、413、415 或 422 时保留队首并逐条重新协商。

此预算不含业务请求、采集中的节点、JSON 编码、gzip、TLS 和进程本身的开销。Python 守护线程和 Node.js 导出连接不阻止应用退出，退出时尚未确认的遥测可能丢失。默认不写磁盘。外部请求的路径可能包含查询参数，接入前检查数据范围。

在 `mini-apm/` 使用 Node.js、Python 3 和系统 `ps` 验证。脚本使用隔离回环端口，输出目录必须尚不存在。

```bash
work=$(mktemp -d)
python3 scripts/check-polyglot-buffer.py --output "$work/outage"
python3 scripts/check-polyglot-buffer.py --output "$work/zero" --unsampled
```

默认依次对两个应用各发 1 万次业务请求、16 并发，模拟收集端至少 30 秒返回 503。脚本另测注册无响应、长连接父子关系、请求头保留、节点及字节裁剪、413 回退和恢复后的 500。`--unsampled` 将普通采样率设为 0，检查慢请求和错误仍能上报。RSS 每约 100 ms 采样，恢复耗时包含等新指标的时间。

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
queue.bytes=0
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


### 日志中心

7072 的 `/#logs` 默认打开应用日志，支持 TRACE、DEBUG、INFO、WARN、ERROR 和 FATAL。搜索 `Order 1 loaded` 可以从成功请求的 INFO 打开调用节点。启动消息和定时任务不需要链路。切到“请求日志”可按路径和 HTTP 状态查 Tomcat 访问日志。链路页的“查看关联日志”按 Trace ID、Span ID 和节点前后各五分钟查询两类日志。

#### 从应用日志文件接入

在 Spring Boot 启用 `logging.file.name` 和 `logging.structured.format.file=logstash`。探针开启 `log.correlation.enabled=true` 可在已支持的 Servlet 请求中写入 MDC。用独立进程读取 JSON Lines，单行最多 128 KiB，每批最多 32 行，确认后更新游标。若应用没有输出某级别，采集进程无法补采。

```bash
python3 scripts/ship-application-logs.py /path/to/application.jsonl \
  --service demo-order --instance order-01 \
  --collector https://127.0.0.1:7072 --ca-file /path/to/ca.pem \
  --token-file /run/secrets/mini_apm_ingest --follow
```

默认采集所有 Logger，可重复传入 `--logger-prefix demo.order.` 限定范围。字段为 `@timestamp`（含时区）、`level`、`logger_name`、`message`，可选成对的 `mini.apm.trace_id` 和 `mini.apm.span_id`。事件标识包含服务、实例、级别、关联标识、原时间、Logger、消息和文件偏移。同一文件重放可去重，同一毫秒内两个相同的物理行仍独立。更换来源、改变文件布局或从旧 ERROR 采集脚本重采历史时可能重复。每个文件只运行一种应用日志采集脚本，默认使用独立的 `.mini-apm.application.cursor.json`。

#### 普通文本和多行堆栈

```bash
python3 scripts/ship-application-logs.py /var/log/orders/app.log \
  --service orders --instance order-01 --format text --multiline auto \
  --collector https://127.0.0.1:7072 --ca-file /path/to/ca.pem \
  --token-file /run/secrets/mini_apm_ingest --follow
```

```text
2026-12-13 10:30:00,001+0800 INFO demo.Import - Reading batch 42
2026-12-13 10:30:00,002+0800 ERROR demo.Import - Bad quantity
java.lang.IllegalArgumentException: invalid number
    at demo.Import.run(Import.java:42)
2026-12-13 10:30:00,003+0800 WARN demo.Import - Skipping row
```

- 文本文件使用 UTF-8。`auto`（默认）将缩进、常见 Java 异常类、Caused by、Suppressed 和 Python Traceback 等续行并入上一条。上例会产生三条事件。任意多行正文使用 `--multiline timestamp`，要求每个新事件以日期时间开头。每行独立用 `--multiline off`。不要把无时间戳的文件配置为 timestamp。
- 支持 ISO 时间和示例格式，无时区按采集进程的本地时区解释。无时间用采集时间，无级别用 INFO。首行识别常见 Logger 前缀，缺省 stdout。首行成对的 `traceId`／`spanId` 或 `mini.apm.trace_id`／`mini.apm.span_id` 可关联调用。截取后的堆栈与正文一起入库和检索。敏感信息策略与现有应用日志一致。
- 单事件大于 128 KiB 或无效 UTF-8 跳过并计入 skipped。每批最多 32 条，消息发出前按 UTF-8 截至 8 KiB，写前脱敏后保留 2 KiB。跟随模式下末行要换行，末组等待约 1 秒静默，更迟的续行可能另成一条。重试等待确认，按文件身份和字节位置断点续读，支持重命名轮转。不要在重试期间直接覆盖源文件。跨文件复制、copytruncate 后偏移复用或修改分组规则时无法保证精确去重。

自定义客户端使用 `POST /v1/application-logs` 和所属租户的上报凭据，JSON 对象的 `entries` 包含 1–128 条记录。每条提供 64 位十六进制 `eventId`、毫秒 `timestamp`、`service`、`instance`、`level`、`logger`、`message`，可以同时省略 `traceId` 和 `spanId`。同一事件重试应保持标识不变，不同事件必须使用不同标识。消息上限 8 KiB，在写队列前按白名单重建并脱敏后最多保存 2 KiB。查看 `counts.applicationLogs` 了解新表行数，旧接口和已关联 OTLP ERROR 仍计入 `counts.applicationErrors`。已有探针协议不变。

#### 检索与保护

`POST /api/logs/search` 接收最多 16 KiB 的 JSON 对象。使用租户查询或管理凭据。审计记录请求 ID、路由和状态，页面不把正文写入地址。

```json
{"q":"Order 1 loaded","kind":"application","level":"INFO","limit":50}
```

- `fromMs`、`toMs` 为 epoch 毫秒闭区间，默认最近一小时，最长一天。`kind` 可选 `all`（API 默认）、`application`（界面默认，含旧 ERROR）、`request` 或 `error`（ERROR 和 FATAL）。`q` 按日志正文或请求路径查不区分大小写的字面子串。单个文本筛选最多 256 字节。
- `service`、`instance`、`traceId`、`spanId` 精确匹配。应用日志的 `level`、`logger` 与访问日志的 `status`（100–599）互斥。搜索覆盖日志正文中保留的多行堆栈，不读独立的 Span 异常字段或 HTTP 请求体。
- 响应有 `logs`、`fromMs`、`toMs`、`hasMore`、`nextCursor`。翻页沿用时间与筛选条件，原样传入上页的 `nextCursor` 作为 `cursor`。每页默认 50，最多 100。`link=matched` 支持跳转，`unlinked`、`missing` 和 `ambiguous` 分别表示无链路上下文、缺失或重复的节点。
- 查看 `GET /api/system/status?light=true` 的 `logSearchAdmission`、`queryAdmission` 和写队列。每租户最多 32 个日志请求排队，等待超过 6 秒或队列已满时返回 503。默认两条读连接最多同时执行一条日志搜索，普通查询共用一个席位，链路有独立准入。
- `MINI_LOG_HINT_HOURS=12` 可选。内嵌库启动时流式扫描最近有数据的 UTC 小时及之前 11 小时，每小时 128 KiB，每租户约 1.5 MiB。默认 0，最大 24。启动会多一次历史正文读取。至少三个字节的 ASCII 与常用汉字组合可跳过确定不匹配的历史前缀。相邻汉字对和 UTF-8 三字节片段共用位图，可能命中的小时仍精确检查。可搜索“库存不足”“订单42”等连续子串。选择「更多筛选 → 匹配方式 → 全部词」可按空格分隔最多八个词。例如 `{"kind":"application","match":"terms","q":"失败 订单"}` 可以命中“订单处理失败”。提交后增量补充分钟倒排和小时摘要，按事件时间滚动，覆盖范围内的迟到日志可直接补位。查看 `emptyLogRanges.summary` 的 `fromMs`、`throughMs`、`incrementalRows`、`paused`。增量计数含已处理的重放输入，不能用作去重行数。
- 「中文分词（全部）」使用内置小词表。以下查询会把“订单失败”拆成“订单”和“失败”，可以找到“订单处理失败”。响应 `terms` 返回实际拆分。未知连续片段保留，不扩展同义词。不选匹配方式时仍查连续文本。`match=any` 按空格分词，匹配任意一个。每种分词方式最多 8 词。多级别使用英文逗号，其他条件同时生效。`exclude` 按一段连续文本排除，应用日志按脱敏后正文判断，大范围排除大量候选时建议缩短时间窗。

```json
{"kind":"application","match":"zh","q":"订单失败","level":"WARN,ERROR,FATAL","service":"orders","logger":"demo.orders.OrderService","exclude":"压测"}
```

- `MINI_LOG_PAGE_CACHE_KIB` 每租户默认 4096，范围 0–16384。设 0 禁用应用日志首页缓存。统计在 `emptyLogRanges.pageCache`，包含已用字节、预算、条目数、命中及未命中次数。字节数按序列化数据、时间戳和条目结构估算，不是进程内存上限。只复用最多 10 秒前、筛选一致、有效范围覆盖本次请求且足以判断下一页的脱敏结果。右端超过原始查询的命中另计入 `rollingHits`，已包含在 `hits` 中。最多 64 条目，按容量提前淘汰。链路写入按 Trace ID 指纹淘汰相关页，切换分区或清理时失效。日志写入使可能受影响的区间失效。空结果复用另计入 `emptyLogRanges.hits`。
- `pageCache.directHits` 属于 `hits`，表示通过日志准入后直接复用已脱敏首页行前缀和游标的次数，省去数据库读连接和整页解析。只有第一页、页长相同、无需截去首行、还能证明有下一行且行前缀不超过 64 KiB 时适用。实时窗口滞后于最新批次时，可根据每个级别最近 16 个无新记录的区间复用。迟到写入清空该级别区间。游标、上下文和 Quack 仍走原路径。
- `pageCache.directEmpty` 记录应用日志精确子串查询被完整小时摘要直接排除的次数。该计数不代表页面命中，仍经过查询准入、鉴权和审计。
- `pageCache.spanBatches` 统计收到链路的写入批次，`spanInvalidations` 统计由这些写入移除的已缓存页面，`spanOverflows` 统计超过 256 个链路片段而清空缓存的批次。旧 ERROR 表有记录时，按服务或实例筛选且可能包含 ERROR 的查询在任意链路写入时失效。统计命中率请取同一时间窗内的命中增量除以命中和未命中增量之和，带游标和上下文请求不计入。

#### 同实例上下文

点击应用日志旁的“上下文”。也可将搜索返回的 `kind`、`eventId` 与 `timestamp` 原样 POST 到 `/api/logs/context`，带同一查询凭据。可选整数 `limit` 表示每侧条数（1–50，默认 10）。返回 `logs` 按时间正序，`anchorIndex` 是从 0 开始的目标位置，`hasEarlier` 和 `hasLater` 表示前后五分钟内是否还有记录。只取同一服务、同一实例的应用日志，跨级别、Logger 和链路。相同毫秒按 Trace ID、Span ID、来源和事件 ID 稳定排序，不能保证跨线程的原始写入顺序。锚点不存在或旧 ERROR 无法唯一定位实例时，返回空数组及 null 索引。访问日志仍按 Trace ID 和 Span ID 反查。

#### 千万条应用日志复测

在 `mini-apm/` 使用 JDK 17 或更高版本和已组装的 DuckDB JDBC。设置 `BINARY` 为 Rust Collector 可执行文件路径。使用新目录，测试库包含 10 小时，每小时 100 万行。生成器的离线内存预算为 3072 MB，与收集端分开。压测在私有副本上运行。输出目录包含临时凭据，对外只分享统计。

```bash
work=$(mktemp -d)
java -Xmx192m --class-path 'collector/target/lib/*' scripts/fixtures/ApplicationLogSeed.java "$work/apps.duckdb" collector-rust/src/schema.sql 10
for hours in 10 1; do
  python3 scripts/benchmark-log-search.py --binary "$BINARY" --fixture "$work/apps.duckdb" \
    --output "$work/range-$hours" --application --hours 10 --window "$hours" \
    --clients 32 --rounds 100 --unique-misses --hint-hours 12
done
python3 scripts/check-application-logs.py --binary "$BINARY" --output "$work/check"
```

默认 `--profile demo` 给两个租户总计 512 MB DuckDB 预算、4 个数据库线程和 16 个 HTTP 工作名额，每租户 2 个读连接。第二租户用于隔离断言。预建 32 条 HTTPS 长连接，按变化的时间上界轮换 INFO、WARN 加服务、DEBUG、TRACE、ERROR、后台消息、最近日志和无命中。每八次有一次无命中，`--unique-misses` 让每次无命中的关键词不同。对照运行可移除 `--hint-hours 12`。不带 `--application` 的旧测试使用 `LogSearchSeed.java`，以访问日志和旧 ERROR 为主，两套结果分开比较。

延迟从发起请求到收完响应。并发阶段另以单客户端逐条写入 INFO，并抽查与空载相同的 50 个 Trace ID。每约 100 ms 用 `ps` 采样收集端 RSS，启动与并发阶段分别统计。数据库内存参数不等于整个进程 RSS 上限。该测试不衡量千万行实时接入、深翻页、全部随机正文或双租户同时满载。

#### 离线冷归档

`archive-logs` 使用已关闭、完成检查点的单租户 DuckDB 文件，按 UTC 整小时的左闭右开区间导出新表 `application_logs`，目标必须是新目录。以下命令覆盖上面测试库的全部时间。用 `search-archive` 从标准输入读取筛选条件，查询区间为闭区间，最长 24 小时。

```bash
"$BINARY" archive-logs "$work/apps.duckdb" "$work/cold" 1699999200000 1700038800000
echo '{"fromMs":1700000000000,"toMs":1700003600000,"level":"INFO","q":"Background reconciliation","limit":2}' | "$BINARY" search-archive "$work/cold"
```

每小时一个 ZSTD Parquet 文件，跳过空小时。回读行数一致后发布 `manifest.json`。读取检查文件类型和大小，不能据此证明防篡改。按租户控制文件权限、加密和备份。只保留新应用日志表，不含访问日志、旧 ERROR 和链路。导出不删除热数据，已有热库留存策略独立运行。

#### 在线冷热联查

给内嵌收集端配置 `MINI_LOG_ARCHIVE_ROOT=/srv/mini-apm/archive`，默认关闭。将单个租户的完整归档放在 `/srv/mini-apm/archive/<tenant-id>/` 下，例如默认租户使用 `default/manifest.json` 及同级分区。请由受信运维确认文件的租户归属。租户目录不存在时仅查热数据，已存在却缺少清单或分区校验失败则启动失败。每个目录一份快照，清单最多 4 MiB，禁止符号链接及 Unix 分区硬链接。每轮轮询该本地目录，先放入新文件，再原子替换清单，已发布文件不可原地覆盖。切换时保留旧文件至旧读者退出。新增分区检查列、行数和时间边界。刷新失败时沿用最近有效快照，前提是旧文件仍可读。外部刷新会停用旧的历史摘要，重启后重新构建。Quack 暂不支持挂载。

页面搜索及上下文自动读两端，`archived=true` 对应“冷归档”。重复导出的同一事件优先显示热库行，要求事件 ID 对应的时间、内容与关联信息不可变。仅配置根目录时归档只读，运维自行管理其保留期。状态中的 `counts.applicationLogs` 只计热行，`emptyLogRanges.archive` 给出清单分区数和冷行数，存在重叠时不应直接相加。

使用上方完整测试库构造不重叠的冷热数据，保留全部链路。以下三轮分别运行原搜索、跨分区混合搜索和上下文压测。每轮使用不同输出目录。

```bash
mkdir -m 700 "$work/archive"
"$BINARY" archive-logs "$work/apps.duckdb" "$work/archive/default" 1699999200000 1700028000000
java -Xmx192m --class-path 'collector/target/lib/*' scripts/fixtures/HotLogSubset.java \
  "$work/apps.duckdb" "$work/hot.duckdb" collector-rust/src/schema.sql 1700028000000
run_log_load() {
  name=$1
  shift
  python3 scripts/benchmark-log-search.py --binary "$BINARY" --fixture "$work/hot.duckdb" \
    --archive-root "$work/archive" --output "$work/$name" --application --hours 10 --window 10 \
    --clients 32 --rounds 100 --unique-misses --hint-hours 12 "$@"
}
run_log_load standard
run_log_load mixed --boundary 1700028000000
run_log_load around --boundary 1700028000000 --context
python3 scripts/check-log-tiers.py --binary "$BINARY" --output "$work/check-tiers"
```

混合轮将四分之一的查询上界放在冷侧，四分之一紧贴分界后，另一半靠近热库末尾。每组都含八种条件，空结果单独验证，其余断言每页实际来源。上下文轮使用分界附近及热库的 100 个锚点循环取前后各 10 条，验证顺序、来源实例、唯一性和锚点。

#### 自动冷热分层与保留周期

仅适用于 Rust 内嵌 DuckDB 的新应用日志表。默认关闭。设置在启动时读取，分区清单可在线刷新。请使用本地、单个收集端独占的新目录，每个租户一个子目录。不要将已有手工归档目录直接改为自动模式。以下示例保留最近 24 个完整 UTC 小时及当前小时在热库，冷数据默认不设过期时间。

```bash
mkdir -m 700 /srv/mini-apm/auto-logs
export MINI_LOG_ARCHIVE_ROOT=/srv/mini-apm/auto-logs
export MINI_LOG_HOT_HOURS=24
export MINI_LOG_RETENTION_HOURS=0
export MINI_LOG_TIER_INTERVAL_SECONDS=60
export MINI_LOG_YIELD_MS=60
export MINI_LOG_HINT_HOURS=12
```

- `MINI_LOG_HOT_HOURS` 默认 0，仅挂载。设为 1–87600 时启用托管。首次启动前停写并备份库，预留复制日志表、WAL 和临时文件的空间。第一次启动会在事务内转换表并校验行数，期间尚未就绪。转换后使用单写线程、每租户 16 MiB 过滤器和批量精确 ID 核查。过滤器饱和会增加复查，重启会重建。取消托管不会自动恢复主键，仍需挂载原目录才能查冷数据。回退到旧二进制前须恢复兼容备份。
- `MINI_LOG_RETENTION_HOURS` 是冷热合计时长。默认 0 永久保留。非零必须大于正的热窗口且不超过 87600。如热窗口 24、总窗口 720，则早于当前 UTC 整点减 720 小时的托管分区会被物理删除，过期迟到数据也会清除。缩短前先检查备份。托管时通用 `MINI_RETENTION_HOURS` 和手工 purge 跳过该表，其他表策略不变。关闭托管前检查通用清理配置。
- 每隔 `MINI_LOG_TIER_INTERVAL_SECONDS`（1–86400，默认 60）检查一次，跨租户串行，每轮最多从热库处理最旧的一个小时，积压需多轮。迟到行与已有小时合并后发布新版本。先同步并核对 Parquet，再发布清单，最后提交热库删除。中断可能留下重叠副本或未引用的文件，重叠结果按不可变 ID 去重。请保留原文件排查，勿手工改写托管清单。DuckDB 删除行后文件大小可能不会立即缩小。
- 对单租户预算 192 至 384 MB 的托管库，开启归档让行且导出时有持续写入时，至少 524288 条的小时分区可拆成最多 8 次热表清理事务。Parquet 和清单仍一次发布整小时。观察 `logTiering.lastMove` 中的 `deleteCommits`（实际清理事务数）、`commitUs`（提交总耗时）、`maxCommitUs`（单次提交最大耗时）。如有迟到日志，`deferredRows` 记录仍保留在热表、等待下轮合并的原有行数，暂不计入 `movedRows`。检查其是否持续增长，并留足冷热重叠的磁盘空间。相同时间戳的密集写入仍可能集中在一个事务。
- 带租户查询凭据查看 `GET /api/system/status?light=true`。在 `logTiering` 中检查 `mode`、`running`、`lastOk`、`startedMs`、`finishedMs`、`failures`、`refreshes`、`movedRows` 和 `expiredRows`。累计数从本次进程启动时算起，迁移量含重放行。清单和文件大小校验不能防篡改。大分区、空间不足或清单接近 4 MiB 时应留意失败计数。

#### 归档限速和存储视图

- `MINI_LOG_YIELD_MS` 默认 60，允许 0–500。正值时每小时按待合并行数每 8.5 万条规划一个等时长分片，最多 12 片。遇到数据倾斜或分片数上限时，单片可能超过 8.5 万行。片间及删除前检查当前租户压力。日志或普通读准入出现排队时，按上个分片耗时休眠一至三个配置周期，首片按一个周期，删除前参考最慢片。近期审计执行停顿、链路活跃或写队列非空时以 5 ms 间隔复查，链路查询耗时达到半个周期（最低 1 ms）时，还会等到最近一次慢查询结束后两个周期再继续，合计单次等待约以四个周期为限。可在 `logTiering.traceYields` 查看因慢查询或审计停顿延长让行的次数。`lastMove.syncUs` 与 `lastMove.maxSyncUs` 分别是本次归档各 Parquet 文件同步的累计值和最大值，单位为微秒，已计入导出耗时。设为 0 时后续写回单文件且不主动等待。该设置不限制每秒字节数。旧版收集端不能识别多文件小时，回退前须恢复兼容的热库及归档快照。
- 开启自动分层和 `MINI_LOG_HINT_HOURS` 后，每租户至少分到 192 MB 和两个 DuckDB 线程时，启动期间用现有读连接并行构建正文摘要与事件 ID 过滤器。完整的 `/api/system/status` 可查 `writerWarmup.parallel` 和 `writerWarmup.elapsedMs`。启动线程在开始接收请求前退出，额外的并发扫描可能增加启动期内存占用。低预算或单线程时顺序构建。
- 单租户内嵌预算在 1 至 384 MB 且开启自动分层时，完成热表转换后先执行一次检查点再加载事件 ID，启动耗时可能增加。初始自动检查点阈值为 4 MiB。单租户 192 至 384 MB 时，首次观察到 WAL 回落或大批删除前改为 32 MiB 兜底，首次后台检查点的 WAL 触发线为 6 MiB，已观察到 WAL 回落且过去 5 秒有写入时降至 3 MiB。之后为 12 MiB，上次后台检查点成功且耗时达到 350 ms、过去 5 秒仍有写入时降至 9 MiB，需写线程空闲且队列为空。相邻常规检查点间隔至少 60 秒，WAL 达到 20 MiB 可提前触发。更小预算仅在大批删除时临时提高阈值。持续上报时，归档发布后在提交前额外让行，等待预算为两倍 `MINI_LOG_YIELD_MS`，上限 120 ms。设为 0 可关闭让行，WAL 调整仍然生效。这段让行单独计入 `logTiering.lastMove.commitYieldUs`，不计入分片让行的 `delayedMs`。详见[批量写入与滚动时间窗口](design.md#11717-批量写入与滚动时间窗口)。
- 192 至 384 MB 的自动分层租户在多分片导出期间观察到至少两批遥测提交后，在每片复制和刷盘前分别按上述预算给写入让行。`logTiering.lastMove` 下的 `copyYieldUs`、`syncYieldUs` 和 `syncUs` 分别记录复制前等待、刷盘前等待、实际同步耗时。三者均包含在 `exportUs` 内。`maxSliceUs` 包含复制和同步，排除主动等待。`publishStartMs`、`publishEndMs` 使用 epoch 毫秒。固定速率压测的 `moves[].stages` 根据这些时间按请求起点分组，写入使用计划发送时刻。发布前包含导出和第一段删除准备，发布后包含删除提交。分组用来排查重叠，短窗口可能没有样本，验收仍用完整归档窗口。
- 上述 192 至 384 MB 租户中，若内嵌库至少 512 MiB，前 45 秒且前 128 个已提交遥测事务内，按含链路的成功提交耗时最多探测 8 次索引内存。只累计 COMMIT 本身耗时，不计行追加、缓存处理和排队。仅在队列为空、维护锁可用且 ART 占用达到 24 MiB 时额外执行检查点。轻量和完整状态都提供 `writerWarmup.indexCheckpoint` 和 `writerWarmup.indexProbeFailures`。固定速率压测用 `fixed.beforeLoad.indexCheckpoint` 记录计时前的数据，`fixed.loadIndexCheckpoints` 记录计时阶段新增的预热检查点次数。端到端回执延迟包含这些检查点，单看 `storageTiming.commit` 会低估预热等待。触发条件和回退详见设计 11.7.17。
- `logTiering.deferredMergeCycles` 记录持续写入期间推迟行组合并的后台检查点次数。连续 5 秒未观察到新遥测批次且 WAL 非空时，可跳过间隔和大小条件，用常规合并设置再做一次检查点，成功后计数归零。无空档时，磁盘碎片可能积累。监控数据库大小和文件系统余量，另行评估低峰期合并停顿。
- `GET /api/system/status?light=true` 的 `logTiering` 增加 `paused`、`yieldMs`、`yieldCount`、`delayedMs`、`activeHour`、`completedSlices` 和 `totalSlices`。进度表示当前 UTC 小时写完的分片数，核对、发布和热库提交成功后才累计 `movedRows`。让行次数和时间从进程启动开始累加。额外等待时如观察到慢链路、审计停顿或写入压力，分别累计到 `traceYields`、`auditYields` 和 `writeYields`，同一次等待可命中多项。归档与上报共用数据库资源，遇到压力时积压可能增加。
- 在 [7072 系统与存储](https://127.0.0.1:7072/?lang=zh-CN#system) 查看。完整接口 `GET /api/system/status?storage=true` 返回 `logStorage`。热库为应用日志表已落盘块的去重估算，未计内存增量、索引和溢出块，顶部数据库大小包含其他表。冷库使用清单文件实际大小，不含未发布文件。横条按行数显示，重叠时不能视为唯一行数。压缩节省比例按最新分区中最多 12 个文件的列块计算，等于 1 减压缩后字节与未压缩字节之比。该数值不代表整库节省率。自动模式每秒检查进度，只读模式每 10 秒刷新状态。配置在启动时生效，页面仅展示策略。
- `MINI_LOG_HINT_HOURS` 启用时增加相邻汉字倒排。精确表最多 8192 个汉字对，超出时按需分配两组固定槽位。12 和 24 小时覆盖的倒排位图上限分别为 1.5 MiB 和 3 MiB，另有词项表及原小时摘要开销。查看 `emptyLogRanges.summary.hanTerms`（精确词项数）、`postingBytes`（全部倒排位图）、`overflowBytes`（其中的散列位图）和 `prunedMinutes`。候选必须通过原文检查。外部清单切换后旧摘要停止生效，需重启预热。
- `MINI_TRACE_CACHE_KIB` 设置单租户内嵌链路详情的响应正文预算，默认 1024，范围 0–4096，0 关闭。每条最多 64 KiB，最多 256 条，连续 10 秒未访问后不可复用，命中会重新计时。此预算不含键、容器和在途响应。查询 `/api/system/status?light=true` 中的 `traceDetailCache`，对比 `hits`、`misses` 的增量，查看 `entries`、`bytes`、`budgetBytes` 和 `ttlMs`。条目按访问检查过期，闲置条目可能仍占预算。关闭时和 Quack 模式均绕过缓存，计数不增加。缓存命中仍计入准入和审计，不计入数据库查询耗时。
- 每个租户的 `traceReservedReaders` 显示预留数。内嵌模式至少两条读连接时预留一条，链路列表、详情和相关节点查询使用 `traceAdmission`。单连接场景和 Quack 共用普通队列。执行线程、磁盘和引擎内存仍然共享。

在 `mini-apm/` 下使用已打包的 `BINARY` 复测，选择距离下一整点足够远的时间开始，避免压测跨整点额外触发一轮。测试仅操作新建的临时库。

```bash
work=$(mktemp -d)
start=$(python3 -c 'import time; print((int(time.time()) // 3600 - 10) * 3600000)')
java -Xmx192m --class-path 'collector/target/lib/*' scripts/fixtures/ApplicationLogSeed.java \
  "$work/zh.duckdb" collector-rust/src/schema.sql 10 "$start"
python3 scripts/check-log-lifecycle.py --binary "$BINARY" --output "$work/lifecycle"
python3 scripts/benchmark-log-search.py --binary "$BINARY" --fixture "$work/zh.duckdb" \
  --tier-start-ms "$start" --application --hours 10 --window 10 --clients 32 \
  --rounds 400 --hint-hours 12 --unique-misses --output "$work/run"
```

该轮每 7 秒检查一次，目标迁移三个小时。按请求开始时间和收集端维护起止时间将样本分为归档前、执行中、任务间隙和结束后。进程 RSS 约每 100 ms 采样，首次转换计入启动阶段。链路抽查及单条写入各独立循环，每次完成后等待 50 ms。详情在 `run/result.json`。另在并发阶段结束后测 15 次“小时切换核验”，核对每小时一个事件，结果单列在 `sparseChinese`。逐次扩展结束时间避免命中首页缓存。相同命令另选新输出目录，加 `--cache-kib 0` 比较关闭首页缓存的性能，或加 `--segmented` 验证中文分词、多个级别、Logger、全部词、任一词及排除短语的组合查询。保持运行足够久以覆盖三次迁移。可用 `--duckdb-mb 384 --cache-kib 1024` 比较较小的数据库和缓存预算，前者由两个租户分摊，后者按租户计算。进程 RSS 还包括数据库预算之外的分配和请求处理开销。

#### 持续 Span 写入与大词表混合复测

使用已打包的 Rust 收集端和上文的 `start`，选择新的工作目录，避免压测跨 UTC 整点。构造器直接采用托管分层使用的无主键应用日志表，保留原有链路索引。不要将生成的测试库用于生产。

```bash
work=$(mktemp -d)
java -Xmx192m --class-path 'collector/target/lib/*' scripts/fixtures/ApplicationLogSeed.java \
  "$work/rich.duckdb" collector-rust/src/schema.sql 10 "$start" --large-vocabulary
python3 scripts/benchmark-log-search.py --binary "$BINARY" --fixture "$work/rich.duckdb" \
  --tier-start-ms "$start" --application --hours 10 --window 10 --clients 32 \
  --rounds 200 --hint-hours 12 --unique-misses --segmented --span-writes \
  --large-vocabulary --output "$work/run"
```

- 本轮通过的配置为 `--duckdb-mb 512 --duckdb-threads 4 --cache-kib 4096`。数据库预算和线程数按两个租户分摊，首页缓存按租户计算。改为 384 MB、每租户 1024 KiB 缓存后，总线程数为 4 和 2 的两轮均出现 Span 上报 503 和归档失败。未确认根因。生产部署前需按实际写入、归档与检索负载复测，给进程额外留出内存。
- 32 个搜索客户端之外，再循环查询链路、写入单条应用日志、写入每条含 8 个 Span 的 gzip 链路。每轮链路写入提交后等待 20 ms，应用日志写入和链路详情读取各等待 50 ms。属于闭环并发，实际写入速率随耗时改变。新链路 ID 与已有搜索结果无关，新增应用日志晚于查询窗口。关联冲突和晚到写入另由 `scripts/check-application-logs.py` 核验。
- 构造 65536 种双字组合，每 10 笔订单更换一次，模拟大词表，不能代表自然中文分词质量。每 64 次搜索有 1 次变换双字词项，逐条核对预期时间与排序。另在并发后验证 20 个分散词项，每个词项对应 100 行，单列 `highCardinalityChinese`，不计入全程吞吐。
- `result.json` 中 `pageReuse` 排除启动探测，`spanWrites` 是每批链路的 HTTP 耗时，`spansPerSecond` 按节点数计。`phases.during` 包含归档让行等待，`peakRssMiB` 是压测阶段收集端的采样峰值。若新机器过快，增加轮数并对照同样轮数的旧版本。

#### 固定速率滚动窗口

沿用上一节的测试库和起始时间。使用独立目录，预留完整的预热、压测、归档和结束校验时间。启动时将前三小时设为待归档范围，跨 UTC 整点后会增加一个符合归档条件的小时。每轮维护最多处理一个小时。若额外维护导致归档量偏离 300 万行，脚本将拒绝该轮。

```bash
python3 scripts/benchmark-log-search.py --binary "$BINARY" --fixture "$work/rich.duckdb" \
  --tier-start-ms "$start" --application --hours 10 --window 10 --clients 32 \
  --hint-hours 12 --unique-misses --segmented --span-writes --large-vocabulary \
  --fixed-seconds 600 --batch-hz 10 --tier-interval 145 --duckdb-mb 512 \
  --duckdb-threads 4 --output "$work/rolling"
```

- `--fixed-seconds` 替代每客户端轮数。搜索并发 32，另有一路链路详情查询、两条独立的定时写入流。每流四条 HTTPS 连接轮流发包，每秒各计划发送 10 批。每批 32 条 INFO 或 4 条各 8 个 Span 的 gzip 链路。写入延迟从计划时间算到 HTTP 回执，包含调度、排队和追赶积压的耗时。查看 `fixed.startDelay` 识别发包落后。QPS 和实际写入率以包含尾部请求排空的总时长计算。
- 日志时钟从合成库末尾开始，与单调时钟同步前移。除每 64 次一次的大词表核验外，搜索使用滚动的十小时窗口。最新页与 INFO 组合查询须能看到窗口内已确认的新批次。检查每个响应的时间范围和条件、最终行数、写入拒绝与失败、冷热覆盖和三次分层。默认租户承担负载，第二租户只测隔离。
- `logTiering.checkpointInputWalBytes` 为最近一次显式后台检查点执行前采样的 WAL 大小，包含等待写线程期间的增长。压测脚本将其保存到 `fixed.checkpointSamples[].inputWalBytes`，与 `lastUs` 对照查看。该大小不包含尚未写入 WAL 的数据，也不等于检查点的实际写盘量。
- `result.json` 的 `intervals` 逐分钟列出读写分位数和采样 RSS。`phases.during` 按写入计划时间或查询开始时间落入维护起止区间统计，包含归档让行。监控 `logTiering.writeYields`、`telemetryTiming`、`storageTiming.commit` 和 WAL 文件大小。通过 `storageTiming.checkpoint` 查看后台检查点耗时和次数，`logTiering.checkpointFailures` 包含未完成的尝试，`lastWalBytes` 和 `checkpointWarmed` 显示最近采样及是否切换到稳态阈值。该计时不包含启动和引擎自动检查点，详细范围见[批量写入与滚动时间窗口](design.md#11717-批量写入与滚动时间窗口)。本机合成负载用于回归，部署时需要按实际日志级别、字段分布和磁盘性能重新验证。
- 固定速率下，`moves[].during` 与 `moves[].after5s` 按每次维护分别统计期间和结束后 5 秒的两路批写与链路查询。`archiveAndRecovery` 汇总所有维护及其后 5 秒内的批写，每个计划时刻最多计一次。最后一次维护若靠近结束，恢复窗口可能不足 5 秒，需核对样本数。`worstScheduledMs` 记录每流全程最慢批次。结合 `moves[].lastMove` 区分文件导出、热表删除、清单发布及提交。
- 可在命令中加 `--max-archive-write-p95-ms 100 --max-rss-mib 500`。脚本写出报告再校验。任一流的归档期间合并 P95 达到 100 ms、缺少样本，或收集端启动及混合负载两段中任一段的 RSS 采样峰值达到 500 MiB，均以非零退出。该检查不约束单次归档和全程 P99，需要单独审阅。RSS 间隔约 100 ms 加采样与状态请求耗时，可能漏掉短峰值，不含压测端。

确认压测进程已关闭数据库后，可用下列命令只读核验。它合并该次新输出目录下的单代 Parquet 文件及热表，对照十个原始小时的计数与九列聚合哈希，并逐条链路检查节点数、按事件 ID 检查新增日志去重。适用于此处全新且无历史残留的固定速率压测目录。

```bash
java -Xmx128m --class-path 'collector/target/lib/*' scripts/fixtures/VerifyLogMix.java \
  "$work/rich.duckdb" "$start" "$work/rolling"
```

<a id="adaptive-alerts"></a>
### 7072 智能异常检测

**入口**　使用内嵌 DuckDB 的 Rust Collector，登录后打开「智能异常」，选择或输入服务名。可用 `/#anomalies?service=demo-order` 分享最新窗口。点击分钟行查看成功和失败各至多三条最慢样本、同服务同分钟的慢 SQL 分组和应用日志入口。参与链路列表按整条链的开始时间过滤，跨分钟调用优先从样本直接进入。Trace ID 链接可进一步定位日志。相同时间出现的 SQL 或日志不能单独证明根因。

**口径**　按服务统计 `traces` 中有 Span 的服务片段，从片段开始时间归入完整自然分钟。P95 使用 `approx_quantile`，错误率取错误片段占比。每分钟至少 20 个样本。只选样本数在该分钟 2/3 到 1.5 倍之间且至少 20 的历史分钟。先取前 24、48、72 小时各自前后两分钟，三天都有样本且共至少 9 个可比分钟时使用日周期基线。否则取前 60 分钟，至少 12 个可比分钟才判定。日周期以 UTC 固定间隔计算，未区分工作日和节假日。基线是历史分钟指标的中位数，MAD 是相应中位绝对偏差。只检测严格超过上限的升高。

- 延迟上限为基线加 `max(20 ms, 基线 × 0.25, 6 × MAD)`。
- 错误率用 0 到 100 的百分数表示。若基线为 p，当分钟样本数为 n，上限为 `min(100, p + max(3, 300/n, 6 × MAD, 3 × sqrt(max(p × (100-p), 100) / n)))`。其中 300/n 对应多出 3 个错误的百分点差，减少低流量的偶发误报。
- 「样本不足」和「无数据」不计为正常。低流量服务可继续使用固定阈值。持续异常可能抬高基线，缓慢劣化仍可能漏检。

**弱异常与降噪**　以上为常规上限。弱延迟幅度为 `max(12 ms, 基线 × 0.15, 3 × MAD)`，弱错误率幅度为 `max(2, 250/n, 3 × MAD, 2.25 × sqrt(max(p × (100-p), 100) / n))`。信号指本分钟超过自身基线加对应幅度。

- 前两个完整分钟里出现过延迟弱信号，当前延迟采用弱上限。错误率需要前两分钟中至少一次超过常规上限，或两次均出现弱信号，当前才采用弱上限。错误率上限不超过 100%。`latencyWeak` 和 `errorsWeak` 标出靠弱上限检出的分钟。
- 超过当前上限后，若延迟比基线高至少 `max(50 ms, 基线 × 0.5)` 或错误率高至少 `max(12, 600/n)` 个百分点，对应指标直接满足告警条件。否则该指标还需要前两分钟内至少一次弱信号。重查同一分钟不会累积次数。`latencyAction` 和 `errorAction` 分别给出 `fire`、`hold` 或 `clear`，实际事件仍取决于已启用的规则和当前状态。

**根因候选**　选中分钟后对比之前 10 分钟，按实例、脱敏 SQL 指纹和直接下游服务各自聚合。入选条件为该分钟至少 3 个样本，历史至少 10 个，平均耗时增加至少 `max(5 ms, 历史均值 × 0.2)` 或估算新增错误至少 2 次。使用当前调用量乘以正向错误率差或平均耗时差估算影响，按新增错误、额外耗时降序取前五。样本优先选错误调用，再按耗时取最慢。一个慢 SQL 也可能计入所在实例的耗时，两项不能相加。

**跨服务排查**　从“下游服务”行可查看样本入口节点、同一个 Trace ID 的下游日志，或在原时间窗打开下游服务。只关联同链路并带有明确出口父节点的跨服务入口。时间归属、耗时和错误取下游入口，允许调用方出口时间领先或落后检索窗口至多一分钟。未采集到下游入口、时钟差过大、仅客户端超时等问题可能不出现在排名中。一个服务同时是多条调用链的下游时，只比较从所选调用方进入的样本。打开下游服务后改为该服务的全部入口。

**故障传播与影响范围**　分钟详情中的 `impact` 展示入口和出口共同报错的调用边。箭头从调用方指向被调用方。点击服务名可在同一分钟继续排查，样本链路链接定位具体的 Span。只从所选入口分别向上、下游追踪，不扩展至同一上游的其他分支。服务和实例计数包含所选服务，同一链路可以经过多条边，不能把各边数字相加。成功降级、缺失节点、时钟偏差大或未采样的请求可能漏计。

最多使用 128 条失败片段去重后的 Trace ID 和 4096 个入口、出口节点，节点范围向两侧各扩一分钟。`truncated` 表示输入超限，`edgeCount` 是分析样本内的服务对总数，`edges` 最多展示 12 条。`linkedTraces` 统计存在跨服务共同报错的样本链路数，`sampledTraces` 表示纳入分析的链路数。采样范围不能推算全部受影响用户，也不能证明调用方和被调用方的因果关系。

**接口和告警**　查询凭据可访问 `GET /api/anomalies?service=demo-order`。可选 `endMs` 为不晚于当前时间的 epoch 毫秒，向下取整到分钟，右端不包含。返回 30 个点及样本数、可比分钟数、基线、上限和异常标记。增加 `view=evidence` 获取结束时间前一分钟的样本、慢 SQL 和 `causes` 根因候选。历史窗口按现存数据重算。

从图表点「创建告警」，以管理凭据保存。API 沿用 `POST /api/alerts/rules`，示例如下。

```json
{"name":"Checkout P95","service":"checkout","metric":"adaptive_p95_ms","windowMinutes":1,"operator":">","threshold":0,"severity":"warning","enabled":true}
```

错误率使用 `adaptive_error_rate`。必须选定一个服务，不能指定实例或通配符。0 是规则占位值，事件保存评估时计算出的实际阈值。每 30 秒评估上一完整分钟，同服务两项共用一次查询。已触发或已确认事件不会重复触发，样本不足保持状态，连续两个可评估的正常分钟后关闭。安装时不会自动为服务创建动态规则。建议先开少数关键服务，观察评估耗时和写队列后逐步扩大。

**复测**　在 `mini-apm/` 下运行，使用已打包的可执行文件。每次使用新目录。脚本在临时端口启动隔离的双租户 HTTPS Collector，合成数据、证书及令牌仅保留在本地目录。压测在常规回放完成后的 30 分钟内启动，按关闭、开启、开启、关闭顺序复制同一回放库，每轮补齐已过去的分钟。两组均保留固定规则和预热，每 5 秒评估一次，开启组另加单服务两条动态规则及每 2 秒一次的图表查询。每个请求都校验响应，503 直接失败。HTTP worker 总数为 `max(16, 2 × clients)`，两个租户均分。每租户两个读连接。

```bash
bin=/path/to/mini-apm-collector
out=$(mktemp -d)
python3 scripts/check-anomalies.py --binary "$bin" --seed 713 --output "$out/replay"
python3 scripts/benchmark-anomalies.py --binary "$bin" --seed "$out/replay" --output "$out/bench" --clients 32 --seconds 30
python3 scripts/check-anomalies.py --binary "$bin" --seed 8931 --output "$out/holdout"
python3 scripts/check-anomalies.py --binary "$bin" --seed 2718 --mild --output "$out/mild"
python3 scripts/check-anomalies.py --binary "$bin" --seed 98747 --mild --output "$out/unseen"
python3 scripts/check-anomalies.py --binary "$bin" --periodic --output "$out/periodic"
python3 scripts/check-anomalies.py --binary "$bin" --cross-service --output "$out/cross"
# 需要 Java 17 及 collector/target/lib 中的 DuckDB JDBC，仅使用新建的测试目录
python3 scripts/check-log-lifecycle.py --binary "$bin" --output "$out/split-cleanup" --split-cleanup
# 仅强制结束脚本自身启动的隔离测试收集端，使用全新输出目录。
python3 scripts/check-checkpoint-recovery.py --binary "$bin" --output "$out/recovery"
# 可选，连续 8 轮写入验证推迟行组合并、空闲恢复、崩溃重放和并行预热后的去重
python3 scripts/check-checkpoint-recovery.py --binary "$bin" --output "$out/recovery8" --cycles 8
```

常规和弱异常回放各有 4 个服务，每项指标含 684 个正常分钟和 36 个异常分钟。`falseFireMinutes` 是正常分钟里满足触发条件的个数，`detectedIncidents` 按每段连续 3 分钟的注入故障计数，每段至少一个触发点就计入。两者都在事件去重和通知静默之前统计。周期场景另测 10 分钟的固定业务峰值，在第四天的峰值中间加入 3 分钟故障。

带归档的混合复测使用上文“大词表混合复测”生成的 `$work/rich.duckdb` 和相同的 `$start`，避免跨 UTC 整点。加 `--aiops` 后额外预热 checkout 服务的 3 天历史和最近 45 分钟，持续补齐新完成的分钟。每 2 秒查询图表，每 10 秒加载证据并评估两条动态规则。32 路并发指日志查询，另有链路详情抽查及两路固定速率写入。该轮评估资源竞争，误报率和召回率单独用带标签回放计算。

```bash
python3 scripts/benchmark-log-search.py --binary "$bin" --fixture "$work/rich.duckdb" \
  --tier-start-ms "$start" --application --hours 10 --window 10 --clients 32 \
  --hint-hours 12 --unique-misses --segmented --span-writes --large-vocabulary \
  --fixed-seconds 150 --batch-hz 10 --tier-interval 32 --duckdb-mb 512 --aiops --output "$out/mixed"
```

长测可改用 `--fixed-seconds 600 --tier-interval 165 --max-archive-write-p95-ms 100 --max-write-p99-ms 100 --max-rss-mib 500`。两条写入流分别检查从计划发送到回执的全程 P99，达到限值就返回失败。默认将审计记录保存在新输出目录。可加 `--audit-dir /mnt/audit/new-test-dir`，让脚本在另一块盘上新建仅当前用户可读写的目录，仍校验审计内容。查看 `fixed.phaseTiming` 获取负载阶段耗时与停顿计数增量，`fixed.storageTiming` 包含预热。`fixed.checkpointSamples` 记录轮询首次观察到的后台检查点完成时间偏移和耗时，轮询间隔内可能漏掉中间事件。`fixed.auditSeparateDevice` 仅比较文件系统设备号，实际物理隔离需核对挂载关系。

报告中 `readyMs` 是等待服务就绪的时间，`writerWarmup` 是其中的写入布局及索引初始化，`fixed.warmupMs` 是就绪后到正式负载前的校验与预置数据耗时。`--max-rss-mib` 检查 `startupSampleRssMiB`、`warmupSampleRssMiB` 和 `peakRssMiB` 的最大值。每轮采样后等待 100 ms，短峰仍可能漏采。固定速率双路写入且有归档时，`worstBatch` 分别记录最慢日志和 Span 批次相对负载起点的计划发送时间、回执时间及按计划发送时间划分的归档阶段。将时间区间与 `fixed.writeStalls` 对照可定位重叠停顿，重叠本身不能证明因果。

固定速率压测可加 `--sample-blocks`。脚本用独立查询 `GET /api/system/status?blocks=true` 在服务就绪、正式负载开始前、负载每 30 秒及结束时采样，之后最多观察 15 秒空闲维护，未主动触发检查点。查看 `fixed.blockSamples` 的文件字节数、WAL、已用块、空闲块、归档行数和检查点次数。空闲样本仍有 `deferred` 时，不能认为合并已完成。空闲期不计入 QPS，`idleSampleRssMiB` 也参与内存验收。`fixed.seedWrites` 统计 AIOps 预置链路的实际请求耗时，含排队、提交和额外检查点。测试库关闭后运行 `scripts/fixtures/VerifyLogMix.java`，对照夹具和结果库的块数、行组数及首列持久化槽位与可见行数的差额。空闲块可以复用，差额可提示待整理的删除记录，两者均不代表文件系统的物理碎片率。

在 macOS 上可另开终端，用 `python3 scripts/sample-file-runs-macos.py logs/p8/last/mini-apm.duckdb` 定期抽样同一份测试文件。只读调用 `F_LOG2PHYS_EXT`，合并相邻设备地址后输出连续区段数 `runs`、文件大小、分配字节和未映射字节。未映射部分可能包括稀疏文件空洞和待分配的写入。写入时采样没有快照一致性，文件大小改变会报错，稍后再取样。APFS 写时复制、共享区段和文件增长都会改变区段数，应对照检查点、归档周期和文件大小解读。这个数不能推算 SSD 内部布局或寿命。只在具备该接口的系统上使用此辅助脚本，收集端不调用它。

对比链路详情性能时，在 10 小时的 ApplicationLogSeed 固定速率测试中加上 `--mixed-trace-ids`，分别设置 `--trace-cache-kib 0` 和 `--trace-cache-kib 1024`。采样线程交替请求预热日志页中的链路和从百万条夹具中按互质步长选出的链路。`traceGroups.repeat` 与 `traceGroups.distinct` 分别记录两组的全程和归档窗口分位数。这是访问模式分组，实际命中与未命中计数见 `traceDetailCache`，压测脚本已扣除预热。不开启混合选项时沿用重复访问模式。

对短时延迟有要求时，加上 `--max-minute-write-p99-ms 100 --max-archive-write-p99-ms 100`。前者检查从压测开始划分的每 60 秒及最后不足一分钟的窗口，按固定速率核对窗口顺序和应有批数。后者同时检查单次归档和合并归档窗口。日志和 Span 两路独立判定，任一路缺少样本或 P99 达到限值均失败。先写出 `result.json` 再判断门限。小窗口的 P99 可能就是最大值，解读时同时查看样本量。

固定速率模式自动启动独立写入进程，需使用支持 `CLOCK_MONOTONIC` 的 Linux 或 macOS。两条定时上报流共用写入进程。主进程仍执行查询、链路探测、AIOps 场景和采样。只用测试租户上报凭据向写入进程传参，令牌不进入命令行或报告。八条上报连接预先建连后再统一发令。固定速率下每个计划发送时刻都要收到成功回执，客户端唤醒延迟仍计入总耗时。

```bash
# 短验收会单独启动 HTTPS 实例并验证中途失去写入进程时拒绝出具成功结果
python3 scripts/check-split-writer.py --binary "$bin" --output "$out/split-check"
# 使用前文的十小时大词表夹具和全新输出目录
python3 scripts/benchmark-log-search.py --binary "$bin" --fixture "$work/rich.duckdb" \
  --tier-start-ms "$start" --application --hours 10 --window 10 --clients 32 \
  --hint-hours 12 --unique-misses --segmented --span-writes --large-vocabulary \
  --fixed-seconds 600 --batch-hz 10 --tier-interval 165 --duckdb-mb 512 --aiops \
  --sample-blocks --mixed-trace-ids --trace-cache-kib 1024 \
  --max-write-p99-ms 100 --max-minute-write-p99-ms 100 --max-archive-write-p95-ms 100 \
  --max-archive-write-p99-ms 100 --max-rss-mib 500 --output "$out/mixed"
python3 scripts/check-mixed-result.py --require-split "$out/mixed/result.json"
```

`--require-split` 要求 `fixed.queryPid`、`fixed.writerPid`、`fixed.collectorPid` 均为不同的正整数，`writerExitCode` 为 0。全程的 `fixed.writeStages` 和每次归档的 `moves[].writeStages` 分别核对两路 `wakeDelay`、`prepare`、`request` 样本数。按各自分布观察延迟来源，采用计划发送至回执的原始 P99 决定是否达标。历史单进程报告可省略此参数复查，输出 `splitWriter=false`。

固定验收使用 1000 万条应用日志、100 万条历史链路、32 并发、600 秒、每路每秒 10 批，每批 32 行，另加 `--sample-blocks --mixed-trace-ids --aiops`。完成后执行 `python3 scripts/check-mixed-result.py "$out/mixed/result.json"`，复核负载、归档、检查点、查询、写入、排队、最终行数、每路全程及各窗口写入 P99 < 100 ms 和四阶段采样 RSS < 500 MiB。脚本返回非零表示失败。可按目标机约定增加 `--min-search-qps`、`--max-trace-p95-ms` 和 `--max-archive-trace-p95-ms`。旧报告的 `diskGuardRecorded=false` 表示没有容量保护证据。仍需另做关库哈希核验和恢复演练。

- `fixed.warmupMs` 从服务就绪算到并发压测开始，含功能检查和可选异常检测数据准备。`fixed.beforeLoad` 是开始前的存储阶段累计值。
- `fixed.slowBatches` 分别统计从计划时刻到回执耗时至少 100 ms 的日志及 Span 批次，列出最慢 32 条，全部达标时仍保留每路最慢一条。`wakeDelayMs` 是压测端从计划时刻到线程被唤醒的延迟，`prepareMs` 包括编码和准备请求体，`requestMs` 从调用 HTTP 客户端到读完回执及客户端记账。后者仍包含客户端调度和网络耗时。`startDelay` 现在两路均计算到请求体准备完成。各阶段不从端到端 P99 扣除。
- `fixed.clientGcPauses` 只观察 Python 写入子进程耗时至少 10 ms 的垃圾回收，不改变垃圾回收策略。`clientGcOverlapMs` 是慢批次与这些时间段的重叠量。离线报告 `worstBatchCheckpoints` 按计划时刻至收到响应的整段时间检查与已记录检查点的交集。重叠用于定位候选原因，不能独立证明因果关系。
- `fixed.writeStalls` 来自同机完整状态。负的 `endOffsetMs` 表示在并发阶段开始前已结束。每次后台检查点还按计划发出时刻落在该区间的样本，分别统计 `logs` 和 `spans` 的端到端延迟。时间戳精度为毫秒，系统时钟跳变会影响对齐。旧版收集端缺少明细时该对象为空。

生产部署希望隔离审计时，使用 `MINI_AUDIT_LOG` 指向独立持久卷的 JSONL 文件。改路径前须核对归档器源路径与已有断点，保留旧审计文件，完成旧文件的归档校验。压测使用的临时目录仅供隔离测试。

### 告警与写入并发压测

从 `mini-apm/` 执行，先构建 Java Collector 和 Rust release。脚本使用新的回环端口和全新目录，无需接入现有 Collector。每轮创建 100 万个合成 MySQL 指标点和 100 条规则，16 路写入共 1 万条 gzip 链路，每条 8 个 Span。另有 2 路链路列表查询和随写入进度发起的 40 次人工评估。DuckDB 256 MiB、2 线程、1 条查询连接。进程 RSS 包含引擎预算以外的内存。

```bash
work=$(mktemp -d)
bin=collector-rust/target/release/mini-apm-collector
python3 scripts/benchmark-alert-writes.py --binary "$bin" --output "$work/shared" --shared
python3 scripts/benchmark-alert-writes.py --binary "$bin" --output "$work/isolated"
python3 scripts/benchmark-alert-writes.py --binary "$bin" --output "$work/burst" --saturate
```

各目录的 `result.json` 包含吞吐、延迟分位数、队列、采样 RSS 峰值和最终计数。加 `--evaluations 0` 可停用夹具规则并跳过人工评估。`--saturate` 单独使用，将告警等待席位设为 1，在计时后并发发起 32 次评估和 16 条已确认链路的重试，校验 503 重试提示和数据去重。请交替顺序重复对照，结合查询 P95 和内存余量选择配置。本机曾出现独立队列写入 P95 升高的轮次，详见[验收记录](progress.md#443-告警与遥测写入隔离)。

### 大数据量查询压测

Rust 内嵌 DuckDB 的 `MINI_QUERY_CONNECTIONS` 按租户设置，默认 2，允许 1 至 8，实际取值受该租户的 HTTP 查询配额限制。多个连接共享该租户的 DuckDB 实例和引擎内存预算。查询配额已满时，每租户的每个独立准入队列最多再接纳 `min(4 × 查询配额, 64)` 个请求等待准入，最长 100 ms。等待席位满或超时返回 503 和 `Retry-After: 1`。状态接口 `queryAdmission` 返回活动配额 capacity、正在占用配额数 active、等待容量 waitCapacity、当前等待数 waiting、累计进入等待数 waited 和累计拒绝数 rejected。上述 100 ms 仅计入取得活动配额之前的等待。Quack 使用一个读会话和独立写会话。大响应的编码和网络缓冲也占用进程内存，调高读连接数前可使用下面的整天窗口测试对照 RSS。

同一租户多人同步查看同一页时，Rust 会合并排队中的链路列表和指标快照查询。匹配所有解码后的参数，游标和时间窗也必须一致。只覆盖 `/api/traces` 列表与 `/api/metrics` 的普通快照和 `hostOverview`，不包含链路详情及其他专用视图。首个请求开始查询就关闭该组。无等待凑批时间，已返回的结果不会复用。各请求分别占用查询配额并独立审计。可用 `GET /api/system/status?light=true` 观察下列字段。

- `queryCoalescing.traceLists` 和 `queryCoalescing.metrics` 各自提供当前待执行组数 `pendingGroups`、累计加入已有组的请求数 `joined`、实际启动的查询流程次数 `executions`。一次执行可能包含多条 SQL。取消、失败和在途请求会使计数之和与 HTTP 成功数不同。查询阶段计时按实际执行组统计。
- `wait` 从首个请求申请准入开始，包含等待读连接的耗时。`fetch` 包含数据库操作和结果构造。`encode` 只计最终响应编码。每项含 `count` 和 `totalUs`，同一进程两个时点的增量相除得到阶段平均微秒数。请求中途取消或失败时后续阶段可能未执行。网络发送不在这三项内，客户端 P95 单独测量。
- `largeResponses` 按租户统计上述接口的大响应。从 `minBytes`（1 MiB）起，每个 HTTP 响应独占 1 个发送席位，`capacity` 固定为 4，`active` 表示当前占用。累计等待次数为 `waited`，等待 5 秒仍无席位时计入 `timedOut` 并返回 503 和 `Retry-After: 1`。计时仅覆盖申请发送席位，客户端收到完整响应的耗时另计。
- 压测默认模拟多客户端刷新相同筛选条件。加 `--distinct-windows` 后，列表和指标每次使用不同的结束时间，均落在夹具数据之后，返回内容保持不变。脚本检查这两类查询都没有被合并。比较两种测试时分别记录 P95、吞吐、采样内存与写入失败，避免把多人刷新同一页的收益外推给独立查询。
- 使用 `--sliding-windows` 可在夹具内逐步回移时间窗，同时切换详情 Trace ID。脚本检查每类响应的摘要互不重复、列表和指标没有合并。对照测试双方须使用相同的滑窗模式和请求数。`--reference` 在预热摘要之外，还按请求顺序核对所有计时响应的 SHA-256。该模式与 `--distinct-windows` 互斥。

从 `mini-apm/` 运行，指定新的夹具文件与测试输出目录。生成器写入 15 万条跨服务链路、120 万个 Span 及 24 小时的 207,360 个指标点。脚本复制已关闭的夹具数据库，在本机独立端口并发查询并持续写事件，分别报告各接口 P95、混合与全天窗口吞吐、各类响应字节数、采样 RSS 峰值和写队列。对同一份夹具运行另一个版本时，添加 `--reference <基线目录>/result.json` 会在计时前逐项核对响应 SHA-256，并报告有差异的查询。

```bash
work=$(mktemp -d)
java --class-path 'collector/target/lib/*' scripts/fixtures/QueryLoadSeed.java "$work/fixture.duckdb" collector-rust/src/schema.sql
python3 scripts/benchmark-query-load.py --binary collector-rust/target/release/mini-apm-collector \
  --fixture "$work/fixture.duckdb" --output "$work/mixed" --clients 32 --repeats 200
python3 scripts/benchmark-query-load.py --binary collector-rust/target/release/mini-apm-collector \
  --fixture "$work/fixture.duckdb" --output "$work/wide" --clients 32 --repeats 25 --wide-clients 32 --wide-requests 64
```

#### 数据库 SQL 反查压测

构建 Java 收集端和 Rust release 后，在有 JDK 17+ 和 `ps` 的本机从主工程运行。选择全新的目录，预留至少 400 MiB 磁盘空间。脚本生成独立的百万条合成 JDBC Span 库，包含 4 个实例及 1 万个指纹，固定时间窗，依次在回环端口启动 3 个临时单租户 Collector，每次关闭后再启动下一次。

```bash
python3 scripts/benchmark-database-sql.py \
  --binary collector-rust/target/release/mini-apm-collector \
  --output /tmp/mini-apm-db-query-check --clients 16 --requests 48 --connections 2
```

默认每轮 12 次排名、36 次明细。对照 8 槽位、8 槽位忙时重试一次和 16 槽位，DuckDB 预算 128 MiB、2 线程。查看 `result.json` 中的成功数、最终 503、重试次数、准入拒绝数、成功请求 P95（含重试等待）和进程 RSS 采样峰值。失败多时只看成功请求的 P95 会低估负载。调高 `MINI_HTTP_WORKERS` 还会增加解码并发，生产环境先按租户数、读写流量与内存余量复验。

### 主机设备并发读写

在主工程、已有 OpenTelemetry Python SDK 测试环境运行。每次使用一个新的子目录，脚本仅连接回环地址，自动启动和停止临时双租户 HTTPS 收集端。输出含测试密钥及本地数据库。单轮预留数百 MiB 磁盘空间。不要同时跑 `check-host-io.py`，大响应会让回环流量持续超过该脚本的恢复阈值。

```bash
work=$(mktemp -d)
binary=collector-rust/target/release/mini-apm-collector
python3 scripts/benchmark-host-io.py --binary "$binary" --output "$work/network" \
  --kind network --clients 16 --requests 2400
python3 scripts/benchmark-host-io.py --binary "$binary" --output "$work/disk" \
  --kind disk --clients 4 --requests 480
```

- `--memory-mb 192 --threads 2 --connections 2` 是每租户的默认压测参数。脚本给两个租户合计设置 384 MB、4 个引擎线程和 32 个 HTTP 工作配额。每租户 2 个读连接。默认租户承担负载，另一个租户验证同一实例目录不可见。
- 先通过 OTLP/HTTP 写入 28 台设备、每台 3,001 个采样时刻、两个方向和三项累计量，共 504,168 点。验证目录排序、每个设备的 3,000 点截断、时间戳、吞吐、IOPS 与平均耗时或错误和丢包速率。计时区间不含造数和预检。
- 每三次查询包含一次目录和两次详情。每个响应都对照预检的 SHA-256。另一个客户端循环上报关联的 Span、应用错误和运行时指标。查询结束后核对入库计数、队列排空、失败、拒绝和回滚。断言失败时进程返回非零。
- `result.json` 的查询和写入 P95 均包含 HTTP 往返与响应读取。RSS 每 100 ms 抽样，覆盖混合读写期间整个 Rust 进程。队列峰值是进程启动以来的计数，包括预先写入指标的阶段。详见[本机结果](progress.md#434-主机设备低内存查询与混合读写)。
