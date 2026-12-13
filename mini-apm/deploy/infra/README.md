# Infrastructure monitoring · 基础设施监控

在目标机器或目标网络运行 OpenTelemetry Collector Contrib，将基础设施指标通过 OTLP/HTTP 发给 mini-apm 的 **Rust Collector**。应用探针无需改动。控制台的 **基础设施 / Infrastructure** 页面按租户列出上报过的实例，可按类型筛选、搜索实例名、查看最近上报时间和指标曲线。清单每页 50 个实例。

| 配置 | 采集源 | 展示指标 |
| --- | --- | --- |
| host | 本机 OS | CPU 各状态利用率、各状态内存、文件系统空间使用量、磁盘和网络接口计数器 |
| kubernetes | kubelet stats/summary | Node 与 Pod 的 CPU 用量、内存工作集 |
| kafka | Kafka 集群元数据与消费位点 | 消费组和主题的总积压、单分区最大积压、有效分区数 |
| redis | Redis INFO | 已连接及阻塞客户端、内存使用量、命中与未命中、命中率、淘汰键数 |
| postgresql | PostgreSQL 统计视图 | 指定数据库的连接数和数据库大小 |
| mysql | MySQL 状态与性能统计 | 各类线程数、InnoDB 缓冲池用量与配置容量 |
| nginx | NGINX stub_status | 分状态连接数、进程启动以来的累计请求数 |

CPU 利用率以百分比展示；Kubernetes CPU 是实际使用的核数，图中小于一核时用 mCPU 表示。NGINX 请求总数会随服务重启重置。实例的最后上报时间可用来识别停止上报的采集器。没有采集到的指标留空。

## 启动一个采集器

下列配置按 **OpenTelemetry Collector Contrib 0.138.0** 验证。使用包含这些 receivers 的 contrib 发行版。先为 Rust 收集端配置租户、HTTPS 和 `MINI_OTLP_PORT`。从本目录运行，每个采集进程选一个目标类型，为同一租户的同类目标指定唯一、稳定的 `MINI_INSTANCE`。配置使用服务名 `infra.<类型>`；应用服务应避开这七个名称。

```bash
export MINI_OTLP_ENDPOINT=https://apm.example.com:4318
export MINI_CA_FILE=/etc/mini-apm/ca.pem
export MINI_INGEST_TOKEN="$(cat /run/secrets/mini-apm-ingest)"
export MINI_INSTANCE=host-a
otelcol-contrib validate --config=file:base.yaml --config=file:host.yaml
otelcol-contrib --config=file:base.yaml --config=file:host.yaml
```

默认间隔 30 秒。主机配置适用于直接在主机运行的进程；容器内运行时，文件系统和操作系统指标取决于挂载与可见命名空间。过滤器只转发各配置列出的指标。内存限制器的软、硬阈值分别为 128 和 160 MiB；这是采集器的背压阈值，部署时仍须为进程分配足够内存。内存发送队列最多容纳 16 批，发送失败或进程重启可能产生缺口。

**中间件**沿用上面的四个环境变量，将第二个文件改为对应的 YAML。一个 PostgreSQL 采集实例监控一个数据库；同时监控多个库时分别设置实例名。用户名和密码通过进程环境注入。Redis、MySQL 示例适用于本机或受保护的网络，远程部署按接收器配置目标端 TLS。PostgreSQL 接收器支持单独指定数据库 CA。上报端的 CA 与数据库的 CA 可不同。

| 配置 | 需要提供的变量 | 目标要求 |
| --- | --- | --- |
| kafka.yaml | `TARGET_ENDPOINT=127.0.0.1:9092` | 可查询主题、分区、消费组和位点 |
| redis.yaml | `TARGET_ENDPOINT=127.0.0.1:6379`、`TARGET_PASSWORD`（无密码时设为空） | INFO 权限；命名 ACL 用户可在 receiver 中指定 username |
| postgresql.yaml | `TARGET_ENDPOINT=127.0.0.1:5432`、`TARGET_USER`、`TARGET_PASSWORD`、`TARGET_DATABASE` | 可连接目标库并读取统计数据 |
| mysql.yaml | `TARGET_ENDPOINT=127.0.0.1:3306`、`TARGET_USER`、`TARGET_PASSWORD` | 可读全局状态；receiver 读取性能统计时需要相应 performance_schema 表的 SELECT 权限 |
| nginx.yaml | `TARGET_ENDPOINT=http://127.0.0.1:8080/basic_status` | 配置可由采集器访问的 stub_status 路由 |

让应用探针的 `jdbc.target.<别名>` 或 OTLP 的 `mini_apm.db.instance` 与此处 PostgreSQL、MySQL 采集器的 `MINI_INSTANCE` 对齐，即可从慢 SQL 调用和链路详情打开同一时段的指标。在数据库指标页点 **关联 SQL** 可按服务反查当前库的调用和链路。[配置与实测步骤](../../../docs/production-ingest.md#从-sql-查看数据库指标)

## 在 Kubernetes 上运行

将一个 DaemonSet 实例放在每个符合调度条件的节点上。示例读取 kubelet 的节点和 Pod 统计，使用 ServiceAccount 和只读的 `get nodes/stats` 权限。要求 Pod 能解析节点名、访问 kubelet 的 10250 端口，并验证其服务端证书。若 kubelet 使用独立 CA，可在配置中修改 `ca_file` 并挂载该 CA。上报端点应当是 Pod 可达的 HTTPS 地址。

先准备 `mini-apm` 命名空间，在本目录执行以下命令。请把示例集群名、端点和证书路径换成实际值。token 文件应只包含令牌本身，无换行。

```bash
kubectl -n mini-apm create configmap mini-apm-infra --from-file=base.yaml --from-file=kubernetes.yaml
kubectl -n mini-apm create configmap mini-apm-env --from-literal=cluster=cluster-a --from-literal=endpoint=https://apm.example.com:4318
kubectl -n mini-apm create configmap mini-apm-ca --from-file=ca.pem=/etc/mini-apm/ca.pem
kubectl -n mini-apm create secret generic mini-apm-ingest --from-file=token=/run/secrets/mini-apm-ingest
kubectl apply -f kubernetes-daemonset.yaml
kubectl -n mini-apm rollout status daemonset/mini-apm-infra
```

节点身份包含集群和节点名；Pod 身份以 UID 开头，并包含命名空间、Pod 名和节点身份。重建同名 Pod 后会得到独立的时间序列。当前配置采集 Node/Pod 的资源使用量，Deployment 副本数、Pod 事件与容器日志属于其他数据源。

### 从应用链路打开请求时段的 Pod 指标

使用 Rust Collector 和标准 OTel SDK 时，为应用 Pod 的容器设置以下环境变量。把 `cluster-a` 改为采集 DaemonSet 使用的集群名；已有 `OTEL_RESOURCE_ATTRIBUTES` 的应用将这几个键合并到原值。应用链路与 kubelet 指标使用同一租户的上报凭据。

```yaml
env:
  - name: POD_UID
    valueFrom: {fieldRef: {fieldPath: metadata.uid}}
  - name: POD_NAMESPACE
    valueFrom: {fieldRef: {fieldPath: metadata.namespace}}
  - name: POD_NAME
    valueFrom: {fieldRef: {fieldPath: metadata.name}}
  - name: NODE_NAME
    valueFrom: {fieldRef: {fieldPath: spec.nodeName}}
  - name: OTEL_RESOURCE_ATTRIBUTES
    value: "k8s.cluster.name=cluster-a,k8s.namespace.name=$(POD_NAMESPACE),k8s.pod.name=$(POD_NAME),k8s.pod.uid=$(POD_UID),k8s.node.name=$(NODE_NAME)"
```

在链路详情中选中对应 Span，点击 **请求时段的 Pod 指标**。查询从该 Span 开始前 5 分钟到结束后 5 分钟的 Pod CPU 和内存工作集。Pod 重建后仍可查看保留期内的旧样本。缺少 UID、窗口中没有样本或匹配多个实例时，页面会显示对应原因。

## 核对数据

打开 `/#infrastructure`，选择类型并点击实例的 **查看指标**。曲线下的 **数据表** 展示原始数值，查询 API 可使用同一服务和实例核对。以下示例查询主机；使用查询令牌访问控制台端口。

```bash
curl --cacert "$MINI_CA_FILE" -H "Authorization: Bearer $MINI_QUERY_TOKEN" \
  --get https://apm.example.com:7072/api/metrics \
  --data-urlencode 'service=infra.host' --data-urlencode "instance=$MINI_INSTANCE" --data-urlencode 'limit=5'
```

接收器支持范围和目标端的配置项见 [Contrib 0.138.0 receivers](https://github.com/open-telemetry/opentelemetry-collector-contrib/tree/v0.138.0/receiver)、[kubeletstats 接收器的权限和证书配置](https://github.com/open-telemetry/opentelemetry-collector-contrib/tree/v0.138.0/receiver/kubeletstatsreceiver) 和 [NGINX stub_status](https://nginx.org/en/docs/http/ngx_http_stub_status_module.html)。

## Host IO

Use the updated `host.yaml` with the Rust collector. In **Infrastructure**, open a host and select **Disk I/O** or **Network**. Search for a device and open its chart. Allow two samples for a rate. **New device alert** preselects that host and device. A rule compares the highest interval value in its window with the threshold. Stale or invalid samples leave the incident unchanged. **View metrics** on an event restores the original device and time window.

更新独立采集器的 [host.yaml](host.yaml)，沿用上方的 `base.yaml` 和唯一的 `MINI_INSTANCE`。默认每 30 秒采样。旧配置缺少设备指标，升级后只能看到新采样的数据。可见设备与操作系统、容器挂载和网络命名空间有关。采集字段见 Contrib 0.138.0 的[磁盘](https://github.com/open-telemetry/opentelemetry-collector-contrib/blob/v0.138.0/receiver/hostmetricsreceiver/internal/scraper/diskscraper/metadata.yaml)和[网络](https://github.com/open-telemetry/opentelemetry-collector-contrib/blob/v0.138.0/receiver/hostmetricsreceiver/internal/scraper/networkscraper/metadata.yaml)定义。

- 在 **基础设施 → 查看指标** 中选择 **磁盘 I/O** 或 **网络接口**。磁盘显示读写吞吐量、每秒操作次数和每次操作的平均耗时。网卡按收发方向展示吞吐量、每秒错误和丢包数。空闲磁盘没有单次耗时。首次采样、计数器回退、采集重启或间隔超过 90 秒时留空。
- 在设备详情点 **新建设备告警**。磁盘读写耗时单位为 ms，磁盘读写或网卡收发吞吐单位为 MiB/s。按窗口内各采样区间的最大值比较，峰值移出窗口且最新采样有效时才可恢复。最新采样过期或无效时保留原状态。整台主机停报需另配[缺测告警](#missing-metrics)。Webhook 路由支持按设备名匹配，例如 `"match": {"service":["infra.host"],"instance":["host-a"],"device":["eth0"]}`。
- 查询目录时省略 `device`，可用 `q` 搜索，用上页末项的设备名作 `after`。详情返回最近 3,000 个时间点，出现 `truncated: true` 时请缩短时间范围核对峰值。下例把 `eth0` 换成实际设备名，磁盘用 `kind=disk`。

```bash
curl --cacert "$MINI_CA_FILE" -H "Authorization: Bearer $MINI_QUERY_TOKEN" \
  --get https://apm.example.com:7072/api/metrics \
  --data-urlencode view=hostIO --data-urlencode "instance=$MINI_INSTANCE" \
  --data-urlencode kind=network --data-urlencode device=eth0
```

在主工程的 OTLP Python 测试环境运行以下命令。脚本启动独立的双租户 HTTPS 收集端和 2 秒间隔的本机采集器，写入 32 MiB 临时文件并通过回环 TCP 发送 128 MiB。需要可见的磁盘和 `lo` 或 `lo0`。测试期间其他回环流量若持续超过 24 MiB/s，恢复检查可能超时。输出目录含临时凭据，只保留在本机。

```bash
python3 scripts/check-host-io.py \
  --binary collector-rust/target/release/mini-apm-collector \
  --contrib /path/to/otelcol-contrib --output "$(mktemp -d)/host-io"
```

小机器可从下列**单租户、内嵌 DuckDB** 配置开始试跑。三个变量设置在 Rust 收集端。独立的 OpenTelemetry 进程沿用原来的配置。

```bash
export MINI_DUCKDB_MEMORY_MB=192
export MINI_DUCKDB_THREADS=2
export MINI_QUERY_CONNECTIONS=1
```

同一批 504,168 条模拟网卡指标下，本机 4 并发、48 次只读查询全部成功。以上参数对应的 P95 约 120 ms，收集端采样 RSS 峰值约 155 MiB。改用 2 个读连接后，P95 约 111 ms，峰值约 219 MiB。小机器可以先保留单读连接。DuckDB 预算仅覆盖部分引擎内存，要给 HTTP、队列及其他进程留出空间。[混合读写测试方法](../../../docs/production-ingest.md#主机设备并发读写) · [实测结果](../../../docs/progress.md#434-主机设备低内存查询与混合读写)

For a single tenant, start with one query connection on memory-constrained hosts. The DuckDB budget does not cap process RSS. Run `scripts/benchmark-host-io.py` in the OTLP test environment to check device curves, throughput, queue drain and memory while sending traces, logs and metrics. Run the loopback alert check separately because load tests generate local traffic.

## Linux process metrics

Use the current Java, Node.js or Python agent with the Rust collector. Run this optional Python 3 sampler in the application's [PID namespace](https://man7.org/linux/man-pages/man7/pid_namespaces.7.html) with access to its procfs entries. Use the same tenant and host instance as `host.yaml`. From `mini-apm/deploy/infra`, set the OTLP origin, CA and instance as above and replace the PID file with your own.

```bash
python3 ../../scripts/collect-linux-processes.py \
  --endpoint "$MINI_OTLP_ENDPOINT" --ca-file "$MINI_CA_FILE" \
  --token-file /run/secrets/mini-apm-ingest --instance "$MINI_INSTANCE" \
  --pid-file /run/order.pid --interval 30
```

Open **Infrastructure → host metrics → Processes**, search by service, instance or PID and open a chart. Follow the trace link to investigate that time range. The reverse lookup on an application instance needs exactly one matching host in the last hour. A first sample has no CPU rate. If the sampler keeps reporting after the host collector stops, instance-wide missing metrics alerts will still see data.

1. 更新应用探针并重新注册。采样器只依赖 Python 3 标准库和同目录的 `_log_shipping.py`。以能读取目标 `/proc/<pid>/stat`、`ns/pid` 和系统 `boot_id` 的低权限用户运行。容器可通过共享目标 PID 命名空间运行独立采样器。跨命名空间直接使用宿主机 PID 可能无法关联。
2. 用 `--pid 1234` 指定固定进程，或用 `--pid-file` 跟随应用重启。两种参数可重复，合计最多 64 个。每轮重读只含一个十进制 PID 的普通文件（最多 31 字节），跳过无效或已退出的目标。默认间隔 30 秒，可配置 1–60 秒。`--once` 只验证单批上报。HTTPS 发送失败会记录错误并丢弃该批，下一轮继续采样。
3. 打开 **基础设施 → 查看指标 → 应用进程**。CPU 使用量按逻辑核计，1 核等于 1000 mCPU。首点、进程切换或采样间隔超过 90 秒时没有 CPU 值。RSS 为 Linux [stat 计数](https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html)的估算值。文件描述符不可读或超过 65,536 时该项留空。查看实例链路时保留所选时段。
4. 从应用实例详情点 **Linux 主机指标** 反查最近一小时。租户、PID 和进程摘要需匹配。旧探针、注册被覆盖、没有采样或匹配多台主机时不会自动跳转。采样器不上传命令行、环境变量、原始启动标识或命名空间。进程指标也计入主机的[缺测告警](#missing-metrics)，该告警不能单独判断 Contrib 进程是否存活。

## Host data sources

Open **Infrastructure → View metrics → Data sources** on a host. The host receiver and the optional process sampler can share an instance. Select **Missing data alert** on each source you actually use. A fresh host sample only restores the host source, and a fresh process RSS sample only restores the process source. These alerts track data arrival by sample time. If all selected processes exit or permissions change, process samples may stop even when the sampler is running.

在主机的 **采集状态** 页，按时间窗分别查看两类来源的最近样本、距窗口结束的时间和分时点数。每行最多 30 格。空格表示该时段没有符合条件的指标，可能与上报频率有关。展开 **分时明细** 可查看精确时间与指标点数。点对应行的 **缺测告警** 新建或编辑该来源的规则。告警事件的 **查看指标** 可还原触发时段，并对照另一个来源。

| 监测目标 | 告警指标 | 哪些数据能解除告警 |
| --- | --- | --- |
| 实例整体 | `infra_missing` | 该实例的任意 OTLP 指标，保留原有行为 |
| 主机采集 | `infra_host_missing` | [host.yaml](host.yaml) 中任一受支持的 Contrib 主机指标，采集范围与指标类型须匹配 |
| 进程采集 | `infra_process_missing` | [Linux 采样器](#linux-process-metrics) 上报的任一进程的有效 RSS 点，无需应用探针注册 |

两条来源规则限定 `infra.host` 和准确实例名，在窗口内缺少对应样本时触发。选择比正常采集周期更长的窗口，默认 5 分钟。若同时配置三条规则，整台主机停报时可能产生三条事件。仅需要判断单个来源时，可按需启用对应规则。两套主机采集器共用一个实例、或同时监测多个进程时，同类数据会合并，无法据此识别单个采集器副本或某一个 PID 退出。其他 OTLP 采集器改写 scope 后可能无法匹配，请先确认本页能看到实际样本。Webhook 路由可以按 `"metric": ["infra_host_missing", "infra_process_missing"]` 分流。

在主工程用已有 OTLP Python 环境、Contrib 0.138.0 和 Docker Desktop 本地 `python:3.12-slim` 镜像复验。脚本启动临时 HTTPS 双租户收集端，将本机 Contrib 与容器内的 Linux 采样器指定为相同的测试实例，轮流停止并恢复。测试用的 PID 1 为采样器自身。需要约 4 分钟，凭据和输出留在本机。

```bash
python3 scripts/check-host-sources.py \
  --binary collector-rust/target/release/mini-apm-collector \
  --contrib /path/to/otelcol-contrib --output "$(mktemp -d)/host-sources"
```

## Missing metrics

在 Rust 控制台的 **基础设施** 列表搜索目标，点击该行的 **缺测告警**。默认窗口为 5 分钟。确认目标类型、实例名和窗口后保存。再次点击同一实例可编辑已有的缺测规则。也可从 **告警中心 → 新建规则 → 指标停报** 输入目标。建议对长期运行的目标启用；Pod 替换后需要切换到新实例或停用旧规则。

- 窗口内没有该实例的任何 OTLP 指标时触发。第一次评估就会读取当前窗口，实例名拼错或从未上报也会触发。默认每 30 秒评估一次，实际触发时间还受调度和写入延迟影响。
- 确认告警后，继续停报不会产生第二条事件。采集恢复且窗口内出现新样本后，下一次评估会自动解除。缺测告警表示指标中断，排查时也要检查采集器、网络、时钟和上报凭据。
- 在告警事件中点击 **查看指标** 会还原触发时的时间窗。停报期间没有曲线是预期现象。切回最近一小时可检查恢复后的新数据。告警规则和事件各自独立翻页，搜索规则支持名称、服务、实例和指标标识。

In the Rust console, choose **Infrastructure → Missing data alert** on the target row. Set a window longer than the normal export interval and save. The first evaluation includes existing data. A window with zero OTLP metric samples triggers an alert. A fresh sample resolves it at the next evaluation. Retire rules for decommissioned targets. A single missing metric will not trigger this rule if others still arrive.

在主工程目录使用已有 OTLP Python 测试环境和本地 Contrib 运行以下命令。脚本启动隔离双租户 HTTPS Collector，实采本机指标，停止并重新启动测试采集器，等待后台自动触发与恢复。测试窗口为 1 分钟，整轮约 2 分钟。输出目录包含临时测试凭据，仅供本机使用。

```bash
python3 scripts/check-missing-metrics.py \
  --binary collector-rust/target/release/mini-apm-collector \
  --contrib /path/to/otelcol-contrib --output "$(mktemp -d)/host-check"
```

## Kafka consumer lag

每个集群启动一个采集器。沿用本页开头的 OTLP 端点、CA 和上报凭据。将 `MINI_INSTANCE` 设为稳定、唯一的集群标识。下例仅适用于本地明文测试，生产环境须按集群配置认证、TLS 和可访问的 broker 地址。消费组和主题很多时，可在 `kafkametrics` 下设置 `group_match` 和 `topic_match` 限定采集范围。[Contrib 接收器配置](https://github.com/open-telemetry/opentelemetry-collector-contrib/tree/v0.138.0/receiver/kafkametricsreceiver)

```bash
export MINI_INSTANCE=orders-cluster
export TARGET_ENDPOINT=127.0.0.1:9092
otelcol-contrib validate --config=file:base.yaml --config=file:kafka.yaml
otelcol-contrib --config=file:base.yaml --config=file:kafka.yaml
```

在 **基础设施 → Kafka → 查看指标** 搜索消费组或主题。选择 **查看趋势**，把最新积压与同一时刻 `kafka-consumer-groups.sh --bootstrap-server "$TARGET_ENDPOINT" --describe --group order-workers` 中同一主题各行的 LAG 之和核对。每次采集仅转发 `kafka.topic.partitions` 和 `kafka.consumer_group.lag`，不采集消息正文。未提交的分区可能返回 −1，未提交任何分区的组可能没有样本。缺少分区或位点时不显示总量，避免误判为零。[采集逻辑](https://github.com/open-telemetry/opentelemetry-collector-contrib/blob/v0.138.0/receiver/kafkametricsreceiver/consumer_scraper.go#L120-L159)

在 **告警中心 → 新建规则 → Kafka 消费积压** 设置消息条数阈值。每个集群、消费组、主题单独产生事件。只评估窗口内最新一次采样，超过 90 秒或数据不全时保持状态。需要发现整个集群停止上报时，另配实例缺测告警。可在 Webhook 路由中使用 `"match": {"consumerGroup": ["order-workers"], "topic": ["orders"]}`。

Open **Infrastructure → Kafka → View metrics**. Search for a group or topic, then select **View trend**. Under **Alerts → New rule**, choose **Kafka consumer lag**. A complete, recent sample is required to trigger or resolve an event. The window limits sample age. One reading can trigger the alert. Select **View metrics** on the alert to see the original time range.

### 单个消费组缺测

在 **基础设施 → Kafka → 查看指标 → 查看趋势 → 消费组缺测告警** 设置窗口，或在告警中心选择 **Kafka 积压缺测**，填写集群实例、消费组和主题。再次从趋势页点击会打开该目标已有的规则。首次评估计入已有数据。建议从 5 分钟开始，给采集、批处理和网络延迟留出时间。

- 最近窗口内始终没有完整分区采样时触发。任一完整采样即可恢复，即使积压是零。只恢复部分分区会保持原事件。可在规则列表按消费组或主题搜索。
- 此规则监控积压数据是否完整。若消费者停止处理消息但仍能查询完整位点，缺测告警不会触发。请同时设置积压阈值。整个集群停止上报时，已配置的组规则和集群规则可能同时触发。
- 对已有 v2 数据库，请在升级前按部署说明备份。新版会自动为规则表添加两列。旧 Rust 版本按固定列数写入，回退须同时恢复升级前的数据库副本。

Choose **Group missing data alert** on a group’s trend page. The rule checks the exact cluster, group and topic. A complete sample, including zero lag, clears the event. Missing partitions keep the event open. This rule cannot detect a stalled consumer whose offsets remain visible. Pair it with a lag threshold.

从主工程目录使用已有 OTLP Python 环境、Docker 和本地缓存的 `apache/kafka:3.9.1` 镜像运行隔离测试。脚本创建临时 Kafka 容器和双租户 HTTPS 收集端，写入和消费 100 条测试消息，并验证一个只有部分位点的消费组。增加 `--group-watch` 会在该容器里删除临时消费组、等待 1 分钟窗口和后台评估，再分两步恢复位点。输出目录须为新目录，含测试凭据，请勿公开。

```bash
python3 scripts/check-kafka-lag.py --binary collector-rust/target/release/mini-apm-collector \
  --contrib "$(command -v otelcol-contrib)" --group-watch --output "$(mktemp -d)/kafka-check"
```

## Database alerts

1. 选择 `base.yaml` 和 `postgresql.yaml` 或 `mysql.yaml`。沿用默认 30 秒周期。每个 PostgreSQL 数据库使用独立的 `MINI_INSTANCE`，避免同一实例名接收多个采集器的数据。采集器使用的连接也可能计入采样。
2. 在 Rust 控制台打开 **基础设施 → PostgreSQL 或 MySQL → 实例**。摘要展示最近一次读数、读数时间及窗口峰值和时间。点击 **峰值告警**，新规则会带入目标，已有规则优先打开启用且较新的那条。也可从 **告警中心** 新建。阈值按实例容量填写，允许 `>` 或 `>=` 和非负整数，时间窗为 1 至 1,440 分钟。默认不创建数据库规则。
3. 告警按实例的窗口最大采样值判断。查看告警时点 **查看指标** 回到原时间窗，再点 **关联 SQL** 查同租户内显式映射到该实例的调用。[配置实例别名和测试脚本](../../../docs/production-ingest.md#从-sql-查看数据库指标)。采样间隔内的短暂高峰可能漏过，页面截断至最近 20,000 个快照时只显示可见峰值，规则仍按完整窗口评估。

| 规则 `metric` | 服务 | 使用的 OTLP 指标 |
| --- | --- | --- |
| `db_pg_backends` | `infra.postgresql` | `postgresql.backends`，指定数据库的连接数 |
| `db_mysql_connected` | `infra.mysql` | `mysql.threads`，仅 `kind=connected` |
| `db_mysql_running` | `infra.mysql` | `mysql.threads`，仅 `kind=running` |

接收器上报单位 `1` 的非单调、累计 Sum，直接读取当前值。MySQL 的 `cached` 和 `created` 均不计入告警。最新采样无效、同毫秒存在多条同类记录、没有样本或距评估时刻超过 90 秒时，原状态不变。过载采样移出窗口且有新鲜正常值后自动恢复。采集器停止上报可另配[实例停报告警](#missing-metrics)。

In the Rust console, choose **Infrastructure → PostgreSQL or MySQL → instance → Peak alert**. Set a count threshold for that target. The rule checks the highest valid reading in the window. A missing, ambiguous, invalid or stale latest sample keeps the previous state. Open **View metrics → Related SQL** to inspect explicitly linked calls in the original time window. For PostgreSQL, use a distinct instance ID for each monitored database.

## Redis alerts

使用本目录的 `redis.yaml` 和 `base.yaml`。设 `MINI_INSTANCE=cache-a`，给采集器配置 Redis INFO 访问权限。每个实例至少等两次采样，再进入 **基础设施 → Redis → cache-a**。在有访问的时间段，选取两次采样时的 `INFO stats`，核对 `keyspace_hits`、`keyspace_misses` 和 `evicted_keys` 的增量。可用当前租户的查询凭据访问 `/api/metrics?view=redis&service=infra.redis&instance=cache-a&fromMs=…&toMs=…`。

**告警中心 → 新建规则** 中选择缓存命中率或淘汰键数。可先在测试环境试用 5 分钟命中率低于 85% 或淘汰数大于 0，再根据业务基线调整。每条规则覆盖本租户所有 `infra.redis` 目标，按实例单独评估。命中率按窗口内的总命中数与总访问数计算。无访问时命中率为空。采样间隔默认 30 秒，超过 90 秒的区间不参与计算。最新样本过期或对应区间无效时，打开的告警保持原状态。

从告警点击 **查看指标 → 查找窗口内的 Redis 调用**，可查看该时间段最慢的 20 次关联调用。应用的 OpenTelemetry CLIENT Span 需要具有以下两个属性。目标名应与采集器的 `MINI_INSTANCE` 完全相同，可用 1 到 256 个 ASCII 字母、数字或 `._-:/`。避免填写带凭据的 URL、Redis 键或命令参数。

```python
span.set_attribute("db.system.name", "redis")
span.set_attribute("mini_apm.redis.instance", "cache-a")
```

The Rust collector evaluates each Redis instance separately. Select **Alerts → New rule**, choose cache hit rate or evictions, then open **View metrics** on a matching event. The call list uses the two client span attributes above. Without an explicit instance match, the list stays empty. Metrics continue to update while the list shows the exact time range of the last manual lookup.

### 可选 HTTPS Webhook

在主工程目录运行。单地址可直接使用以下命令，多个接收地址请用[路由配置](#alert-routing-and-silences)。URL 文件只写一行 HTTPS 地址，查询令牌和 URL 文件仅限运行用户读取。预先创建仅运行用户可访问的状态目录。使用系统信任的证书时可以省略对应 CA 选项。

```bash
python3 scripts/forward-alerts.py \
  --collector https://apm.example.com:7072 --tenant default \
  --token-file /run/secrets/query.token --ca-file /etc/mini-apm/ca.pem \
  --webhook-file /run/secrets/webhook.url --webhook-ca /etc/mini-apm/webhook-ca.pem \
  --state /var/lib/mini-apm/alerts.sqlite
```

转发器每 10 秒检查一次该租户的所有告警，包括普通应用规则。首次启动默认从当前时间开始。对新状态可用 `--since-ms 0 --once` 补发库内历史事件一轮。更换 Collector、租户或 Webhook 地址会启用独立进度。重启沿用 SQLite 中的进度和最近 5 分钟的投递回执。

接收方处理 JSON POST，字段包括 `tenant`、`id`、`instance`、`metric`、`triggerValue`、`threshold`、`changedAtMs` 和 `status`。触发、恢复、关闭分别对应 `firing`、`resolved`、`closed`。恢复通知中的 `triggerValue` 仍是最初触发时的值。成功须返回 2xx。网络错误、408、429 或 5xx 在本轮间隔 1、2、4 秒重试，失败后保留进度。持续失败会阻塞该通道后续通知。接收端应持久化 `Idempotency-Key` 去重，避免响应丢失或转发进程中断引起重复处理。确认操作不发送通知。

用已有 OTLP Python 测试环境运行隔离回归。输出目录必须尚不存在，包含临时令牌和私钥，请勿公开。脚本构造 53 个实例，验证两类告警、翻页、重复上报、租户隔离与本机 HTTPS 接收器 503 后重试。

```bash
python3 scripts/check-redis-alerts.py --binary collector-rust/target/release/mini-apm-collector \
  --output "$(mktemp -d)/redis-check"
```

## Alert routing and silences

In the Rust console, open **Alerts → Silences → New silence**. Specify one service and optionally a single instance. Leave the local start time blank to begin immediately. Alerts remain visible and actionable. A trigger and its recovery within the same silence generate no webhook. An incident still open at the end becomes eligible for delivery. Upgrade the collector and forwarder together. Use one forwarder per tenant with up to eight HTTPS receivers. The sample below routes critical Redis notifications to the cache team and missing host or Kubernetes samples to operations.

在 **告警中心 → 通知静默** 中可创建、取消和查看历史。需要管理权限才能改动。只填写服务名会匹配该服务的所有告警，指定实例则只匹配带有该完整实例名的事件。还没有实例字段的普通应用规则请按服务静默。可以提前 90 天预约，持续 1 到 10,080 分钟。相同目标的静默不能重叠或首尾相接。维护原因会显示在租户内，请勿填写凭据或其他敏感数据。

通知按**事件发生时间**判断。维护开始前已触发的告警不撤回，在静默中恢复时，结束通知延迟到窗口结束。静默内触发且在窗口结束前已恢复或关闭的事件只保留在告警中心。其余受影响的通知在到期或提前取消后的下一次轮询投递。确认操作不改变静默安排。旧版转发器只读原始事件流，使用静默前应同步更新收集端和转发器。

### 配置接收人

保存为 `/etc/mini-apm/routes.json`。每个接收器使用单独的 HTTPS 地址文件。相对路径以配置文件所在目录为准。

```json
{
  "tenant": "default",
  "receivers": [
    {
      "name": "cache-team",
      "webhookFile": "/run/secrets/cache.url",
      "match": {"service": ["infra.redis"], "severity": ["critical"]}
    },
    {
      "name": "operations",
      "webhookFile": "/run/secrets/ops.url",
      "webhookCa": "ops-ca.pem",
      "match": {"service": ["infra.host", "infra.kubernetes"], "metric": ["infra_missing"]}
    }
  ]
}
```

```bash
python3 scripts/forward-alerts.py \
  --collector https://apm.example.com:7072 --tenant default \
  --token-file /run/secrets/query.token --ca-file /etc/mini-apm/ca.pem \
  --routes-file /etc/mini-apm/routes.json --state /var/lib/mini-apm/default.sqlite
```

- `match` 必填。支持 `service`、`instance`、`severity`、`metric`、`ruleId`、`device`、`consumerGroup` 和 `topic`，同字段多个值任选其一，不同字段须全部满足，区分大小写。明确写 `{}` 表示接收该租户的全部通知。未命中任何接收器的事件不会外发。不同接收器可同时命中同一个事件。
- 接收器名称和地址均须唯一。每个接收器独立轮询、重试并维护游标。一个地址持续失败不会拖住其他地址。每租户使用独立状态文件，同一目标只运行一份转发器。修改配置后重启。保持相同 URL 时会沿用进度，新增匹配条件可能补发最近 5 分钟内尚未送达的事件。不要将 URL、凭据或本地状态文件提交到版本库。
- `notifyAtMs` 是最早可发送时间，`changedAtMs` 仍是状态实际变化时间。HTTP 2xx 表示接收端接受了请求，不能证实值班人已阅读。

### Escalation for unacknowledged alerts

Add a receiver with `escalateAfterMinutes` to notify a backup only while an incident remains unacknowledged. Use separate endpoints for each tier. Each delay is relative to the first time the original notification was eligible for delivery. Acknowledgement stops further escalation. A receiver that accepted an escalation gets one subsequent resolution or closure if it still matches the route.

在上面的 `receivers` 列表中追加下面两项，保留原有的 `cache-team` 首次通知。严重 Redis 告警到 5 分钟仍无人确认时通知二线，到 15 分钟仍未确认时通知负责人。在告警中心点击「确认」即可停止后续升级。每个 HTTPS 地址单独放在相应文件内。

```json
[
  {
    "name": "cache-backup",
    "webhookFile": "/run/secrets/cache-backup.url",
    "match": {"service": ["infra.redis"], "severity": ["critical"]},
    "escalateAfterMinutes": 5
  },
  {
    "name": "cache-lead",
    "webhookFile": "/run/secrets/cache-lead.url",
    "match": {"service": ["infra.redis"], "severity": ["critical"]},
    "escalateAfterMinutes": 15
  }
]
```

- 延迟须为 1 至 10,080 的整数分钟。省略该字段的接收器继续按原流程收取首次和结束通知。每级独立计时，无需等待前一级投递成功。转发器默认每轮结束后等待 10 秒，实际送达还受队列、重试及网络影响。
- 若触发时已处于维护静默，从静默结束或提前取消的时刻开始计时。若计时中途进入静默，则保持原截止时间，静默期间不发送。解除后仍超时且未确认才升级。每次尝试前都会复查状态，已发出的请求无法撤回。
- 升级负载包含 `status=escalated`、`escalateAfterMinutes`、`triggeredAtMs`、`changedAtMs`（升级截止时间）及 `notifyAtMs`（考虑截止时间处的静默）。告警中心仍显示待确认。恢复或关闭后，仅向已有成功升级回执并且仍匹配的升级接收器发送 `resolved` 或 `closed`。接收方须按 `Idempotency-Key` 去重。
- 首次启用新地址会检查所有尚未确认的超时事件，包括转发器启动前的事件。`--since-ms` 仅用于普通通知。升级地址的成功回执按收集端、租户、地址和事件保留至结束通知成功。保留 SQLite 状态文件，确保同一地址只有一个转发器运行。丢失状态或更换地址可能再次触发升级，并失去对旧地址的恢复跟踪。
- 先升级 Rust Collector 和转发器，再启用新配置。可用下面的脚本在本机验证，运行约 1 分钟。它仅向临时 HTTPS 测试服务发送消息。查看下方投递历史，按 `phase=escalated` 和 HTTP 状态核对结果。

```bash
python3 scripts/check-alert-escalation.py --binary collector-rust/target/release/mini-apm-collector \
  --output "$(mktemp -d)/escalation"
```

### On-call rotations

A rotation selects one HTTPS destination per incident. It uses the notification's eligible time after maintenance silences, including when replaying older events. Recovery goes to the member who received that alert, even after a shift change. Use Python 3.9+ with IANA time zone data. Deploy `_on_call.py` beside `forward-alerts.py` and `_log_shipping.py`. Keep member names stable until their incidents close.

在 `routes.json` 中为接收器指定 `rotation`，与同级的 `webhookFile` 二选一。每个成员对应一个 HTTPS 地址文件。下面的上海时间排班让 `day` 负责工作日 09:00 至 18:00，`night` 负责其余时间。周一午间另安排一小时替班。

```json
{
  "tenant": "default",
  "receivers": [
    {
      "name": "operations",
      "match": {"severity": ["critical"]},
      "rotation": {
        "timeZone": "Asia/Shanghai",
        "members": [
          {"name": "day", "webhookFile": "day.url"},
          {"name": "night", "webhookFile": "night.url"}
        ],
        "shifts": [
          {"days": [1, 2, 3, 4, 5], "at": "09:00", "member": "day"},
          {"days": [1, 2, 3, 4, 5], "at": "18:00", "member": "night"}
        ],
        "overrides": [
          {"start": "2026-12-14T12:00:00+08:00", "end": "2026-12-14T13:00:00+08:00", "member": "night"}
        ]
      }
    }
  ]
}
```

**先预览，再启用。** 预览读取本地配置和地址文件，无需令牌、收集端或状态库，不发请求。下例输出 `operations` 当班成员 `night`。将时间换成 `now` 查看当前安排。随后沿用上方 `--routes-file` 命令启动。排班文件修改后需重启转发器。

```bash
python3 scripts/forward-alerts.py --tenant default \
  --routes-file /etc/mini-apm/routes.json --preview-at 2026-12-14T12:30:00+08:00
```

- 使用 Python 3.9+ 和系统 IANA 时区数据。每个轮值组允许 1 至 32 名成员、1 至 168 条交班规则。周一到周日用 1 至 7 表示。每个交班点从所在分钟开始生效，持续到下个交班点，自动跨夜跨周。时间按当地钟面判断，夏令时跳过的分钟不会出现，重复小时两次使用相同排班。同一天的同一分钟只能指定一次。可选 `overrides` 最多 128 条，使用带 UTC 偏移或 Z 的时间，含起点、不含终点，允许首尾相接，不能重叠。
- 每组占用一条接收路径，组内共用该路径的 `webhookCa`。所有地址须唯一，成员名在组内唯一。成员名和组名只用英文字母、数字、点、下划线和连字符，最多 64 字符。普通通知和升级通知可分别配置轮值组。升级路线在 `rotation` 同级配置 `escalateAfterMinutes`。
- 首次投递按 `notifyAtMs` 查班。静默导致延后时按解除静默的时间选人。补发历史数据也按历史时间与当前配置计算，请保留相关排班。交班不会再次发送已投递的告警。正文的 `onCall` 包含 `rotation` 和 `member`，投递历史的 `receiver` 形如 `operations/night`。
- 只有收到成功回执的成员才收到仍符合匹配条件的恢复或关闭通知。保留 SQLite 状态、组名和成员名。可以把成员从新排班移除，但在旧告警结束前应保留该成员的地址配置。提前删除时转发器报错并保留回执，恢复配置后可补发。成员地址文件的内容更新后，旧告警也使用此成员的新地址。固定接收器改成轮值组会启用独立进度。
- 投递失败时，本轮跳过该成员余下的通知，继续尝试其他当班成员。普通通知游标暂不前进，下轮按成功回执去重。长期故障会增加回扫和本地回执占用。接收端仍须按幂等键去重。

在已有 OTLP Python 测试环境中运行约一分钟。只访问临时 HTTPS 回环服务，输出目录含测试密钥，请保留在本机。

```bash
python3 scripts/check-alert-rotation.py --binary collector-rust/target/release/mini-apm-collector \
  --output "$(mktemp -d)/rotation"
```

### 查询本机投递历史

```bash
python3 scripts/forward-alerts.py --tenant default \
  --state /var/lib/mini-apm/default.sqlite --history 20
```

只读打开本机状态文件，不访问网络。按时间倒序返回 JSON 行。按 `eventId`、`phase` 和 `receiver` 核对具体通知。每轮投递从 `attempt=1` 开始，`httpStatus=0` 表示网络层未收到 HTTP 状态。每个状态文件最多保留最近 10,000 次尝试，每次可查 1 到 1,000 条。历史不保存消息正文、URL 或令牌。文件权限决定谁可以查阅本机历史。

已有 OTLP Python 验收环境可使用以下脚本。运行约一分钟，在回环地址启动双租户收集端及 HTTPS 测试接收器，实测分流、503、取消、自然到期、重试去重及历史查询。

```bash
python3 scripts/check-alert-routing.py --binary collector-rust/target/release/mini-apm-collector \
  --output "$(mktemp -d)/routing"
```
