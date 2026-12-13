# mini-APM 商业能力对标与路线图

日期 2026-12-10。基于本机源码、已有真实请求验收和厂商公开文档。建议首发范围为单客户、单实例、可离线交付的 Java 应用性能监控，保留 Node.js 和 Python 演示已验证的跨语言能力。试点的服务数量、持续流量、留存周期和支持矩阵以目标客户环境为准。

## 日志易架构对照

[29 项能力对照与验收顺序](rizhiyi-comparison.md)覆盖日志检索、交易链路、采集、管理和权限。7072 [日志中心](production-ingest.md#日志中心)已可搜索带或不带链路的六级应用日志，关联日志支持定位调用节点，再按 Trace ID 和 Span ID 查看关联日志。已支持文本、多行堆栈、同实例上下文与小时级冷归档联查。下一步优先补租户内访问范围、保存查询及自定义日志源，再扩展业务流水号关联。

## 当前能力与差距

| 场景 | mini-APM 当前能力 | 商业产品参照与差距 |
|---|---|---|
| 收集与追踪 | 三语言探针、W3C `traceparent`、HTTP/JDBC、调用树、瀑布、Call Map、历史查询。两条跨语言演示链各验证过 8 个 span。 | Bonree ONE 公开覆盖更广的语言、框架和中间件。我们的 Java 点位集中于 Jakarta Servlet、特定 JDBC 驱动及 `HttpURLConnection`，真实演示的数据库为 H2。先补目标客户的 HTTP 客户端、数据库驱动及线程池上下文传播，之后再扩展消息队列、缓存和其他语言。[Bonree ONE APM](https://cn.bonree.com/s/apm) |
| 应用和接口 | 总览有 RED（请求量、错误率、耗时）、慢接口、慢 SQL、错误排行和服务拓扑。 | Datadog 将接口、版本发布、错误组及相关链路放在服务详情页。我们缺统一的服务／环境／版本／归属模型、接口详情、发布事件和版本对比。[Datadog 服务详情](https://docs.datadoghq.com/tracing/services/service_page/) |
| 指标可信度 | 总览和请求型告警按已入库的 `traces` 行统计；Java 当前按各服务的入口结束时独立决定保留，慢请求及错误优先保留。 | 降低采样率会改变请求指标口径，跨服务也可能只保留部分链路。Datadog 的原生 Trace Metrics 按全流量计算，OpenTelemetry SDK 采样可能改变口径。需要独立于链路留存的请求计数、错误计数和耗时直方图，并按完整链路验证采样一致性。[Datadog Trace Metrics](https://docs.datadoghq.com/tracing/metrics/metrics_namespace/) · [OpenTelemetry Sampling](https://opentelemetry.io/docs/concepts/sampling/) |
| 故障定位 | 已有链路到指标跳转、错误排行和 Java 异常栈采集。Rust 版按 Trace ID 和 Span ID 关联请求日志及脱敏应用错误。 | 缺错误指纹与生命周期、发布变更关联。成熟平台可通过服务、版本和 traceId 下钻日志。Dynatrace 还结合拓扑、事务和代码证据归并异常并分析影响范围。[Datadog 日志与链路](https://docs.datadoghq.com/tracing/other_telemetry/connect_logs_and_traces/) · [Dynatrace 根因分析](https://docs.dynatrace.com/latest/intelligence/root-cause-analysis-concepts) |
| 告警值班 | 规则、重复抑制、确认、恢复、关闭和证据跳转已在本地验证。 | Rust 版已在本机验证实例缺测、多接收器路由、维护静默、重试和投递历史。已在回环 HTTPS 服务验证自动升级、周排班和临时替班。仍需实际值班通道验收和 SLO 错误预算告警。[Bonree ONE 告警组件](https://one.bonree.com/docs/whatnew/2024release/) · [Datadog SLO 告警](https://docs.datadoghq.com/monitors/types/slo/) |
| 存储、可靠性与接入 | DuckDB 单写持久化、幂等写入、四类数据重启恢复。历史 JSONL 已做样本迁移复跑；批量坏行、断点和规模验收仍待完成。 | 缺客户规模下的持续压测、备份恢复演练、容量与积压监控验收。探针有基础缓冲，Java 有有限重试；缺跨语言统一的丢弃和重试可观测性。自定义 gzip JSON 入口需兼容保留，同时可通过 OTLP 接入标准采集生态。[OTLP 规范](https://opentelemetry.io/docs/specs/otlp/) · [OpenTelemetry Collector 可靠性](https://opentelemetry.io/docs/collector/resiliency/) |
| 权限与部署交付 | 本地启动脚本、JVM 参数敏感字段掩码。收集端当前按端口监听，查询、上报、规则与清理路由在同一服务中提供。 | 对外试点前需可配置监听、上报认证与控制台角色隔离、TLS 交付、清理审计、限制报文解压后大小，以及 SQL 参数、URL 与异常数据脱敏。后续再覆盖组织身份集成和多环境访问范围。[Bonree ONE 身份与访问管理](https://one.bonree.com/docs/whatnew/2024release/) |
| 深度观测 | 有 JVM 运行时指标、SQL span 和基础服务拓扑。 | 持续 Profiling、数据库执行计划、Kubernetes 纵向归因、RUM、合成拨测和业务链路编排属于扩展。按客户现场的排障瓶颈安排。[Datadog 服务详情](https://docs.datadoghq.com/tracing/services/service_page/) · [Bonree ONE 业务链路](https://one.bonree.com/docs/observe/insight/corelink/FunctionalOverview/) |

## 分阶段路线图

| 阶段 | 交付内容 | 退出标准 |
|---|---|---|
| P0 · 数据可信与可部署 | 核对 M9-3/4 剩余验收；采样前统计请求和错误及耗时直方图，按路由模板归一化；链路采样一致性与缺段提示；上报与管理权限、报文上限、脱敏；Linux 离线安装、回滚、备份恢复和基准测试。 | 固定请求集在 100% 和 10% 链路保留设置下，请求／错误计数一致，分位数落在预先声明的直方图误差范围；验证跨服务链路保留规则。5 万个 trace 上报对象、约 40 万 span、单实例 24 小时指标下，实测列表、详情和 1 小时指标 P95，对照既有 500 ms 目标。另记录写入速率、读写并发、积压、存储增量、探针对业务 P99 的影响及恢复结果。 |
| P1 · 单客户试点 | Java 优先的框架兼容矩阵；服务详情按环境和版本过滤，补接口详情、发布标记、异常指纹、按 traceId 查结构化日志；选一条通知通道，实现告警与恢复通知、重试、静默和基础负责人路由；整理安装与值班手册。 | 选定一条实际业务链，在客户授权的非生产环境完成“发版 → 延迟或错误升高 → 通知到达 → 服务详情／trace／日志定位 → 恢复通知”；停收集端、通知超时、失败重试、权限隔离和卸载回滚有可复查记录。 |
| P2 · 多团队与较高流量交付 | OTLP 先接 Trace，再按需求接 Metrics／Logs；SLO 与错误预算；按环境或组织授权；保留配额、恢复目标和部署升级流程。按目标负载决定是否分离接入、查询与存储。 | 同时具备自研探针和独立 OTel 数据源的实测；通过目标负载下的持续写入、并发查询、权限范围、保留策略与恢复演练。RPO/RTO 和容量范围采用实测记录。 |
| P3 · 深度诊断 | 先实现异常、下游依赖、版本变更和指标的可解释关联；按客户需求选 JFR Profiling、数据库深度分析、Kubernetes 元数据或业务链路编排。 | 用已知原因的演练验证证据链接、影响范围和定位准确性。RUM、合成拨测、Go／.NET 按试点需求排序。 |

## 首个执行包

1. 先做可复跑的容量及探针开销基准，补导入坏行与中断恢复。持续写入和选择性查询都要测，报告机器配置、数据分布、并发数、P50/P95/P99、失败与拒绝数量。
2. 并行设计请求计数和耗时直方图的数据口径，以及默认保留、慢／错优先保留和跨服务缺段的界面语义。旧 trace 统计应继续可查询并标注来源。先做 Java，跨语言沿用相同的指标语义。
3. 在客户数据进入前完成权限和脱敏验收。用假数据检查 URL 查询参数、SQL 字面量和绑定值、异常文本与栈的采集范围。控制台读者、值班人员、管理员和上报客户端分别验证允许的操作。
4. 单客户试点用压测、容灾和排障演练结果确定交付承诺。若单机存储满足客户目标，可继续沿用 DuckDB；到达明确的容量、隔离或高可用要求时再选外部存储和部署拓扑。

当前实现与验收记录见 [progress.md](progress.md)。现有 5 万 trace 对象、约 40 万 span 和 P95 目标来自 [design.md 第 11.10 节](design.md#1110-验证与验收)。这份路线图给出建议顺序和验收口径，具体排期依赖客户环境、样本和实施人员投入。

接收优化、可复跑基准、DuckDB 部署参数与 Java 异常采集已进入实现，部署配置和样例见 [production-ingest.md](production-ingest.md)。客户环境中的鉴权、探针影响和容量承诺仍需单独验收。

## Apache SkyWalking 11.1.0 专项对比

比较范围为 SkyWalking OAP 11.1.0 的官方文档，以及 mini-apm 的基础设施页面、采集配置及本机验收记录。官方发布页将 11.1.0 列为稳定版本。mini-apm 的实测范围见进度 4.20–4.54；本轮未运行 SkyWalking，两边的吞吐和资源开销没有同机对照数据。[SkyWalking 发布记录](https://skywalking.apache.org/downloads/) · [mini-apm 验收记录](progress.md)

| 值班时要回答的问题 | mini-apm 已有证据 | SkyWalking 的实现与我们的差距 |
| --- | --- | --- |
| 一条 500 在哪一跳失败？ | 三语言探针可跨服务传播 traceparent；真实 500 已按 Trace ID、Span ID 对齐请求日志、异常栈和脱敏 ERROR。 | SkyWalking 覆盖更多语言探针、服务拓扑及性能剖析。mini-apm 对 HTTP/JDBC 故障已有可演示的定位路径，异步消息的生产、消费和重试关联仍待扩展。[官方能力目录](https://skywalking.apache.org/docs/main/v11.1.0/en/setup/backend/marketplace/) |
| 是主机资源紧张，还是某个进程拖慢应用？ | 主机 CPU、内存、文件系统、磁盘 I/O 与网卡吞吐已在 macOS 实采。支持实例停报、设备吞吐和磁盘耗时告警。主机与进程可[分别监测停报](../mini-apm/deploy/infra/README.md#host-data-sources)，能还原告警窗口内另一来源的指标点。Linux 已实测[按进程关联三种应用探针](../mini-apm/deploy/infra/README.md#linux-process-metrics)，支持按时段查看关联链路。 | SkyWalking 的 Linux 监控有 node-exporter 与 hostmetrics 等接入路径，覆盖网络和进程指标，具体指标取决于采集源。还需实测 Linux 设备差异和非特权容器的可见范围。[Linux 监控](https://skywalking.apache.org/docs/main/v11.1.0/en/setup/backend/backend-vm-monitoring/) |
| 请求变慢时，究竟是哪一代 Pod 出问题？ | 在单节点 k3s 重建同名 Pod 后，从旧请求打开了旧 UID 的 CPU 和内存工作集。双租户隔离通过。DaemonSet 直连 kubelet 的部署路径待验收。 | SkyWalking 可通过 kube-state-metrics 与 cAdvisor 获取集群对象和资源数据，也支持按配置建立不同观测层之间的关系。我们缺工作负载归属、重启与就绪状态和事件时间线。[K8s 采集](https://skywalking.apache.org/docs/main/v11.1.0/en/setup/backend/backend-k8s-monitoring-metrics-cadvisor/) · [服务层级](https://skywalking.apache.org/docs/main/v11.1.0/en/concepts-and-designs/service-hierarchy/) |
| Redis、数据库或消息队列是否拖慢请求？ | Kafka 消费积压及单组缺测已验证，包括删除测试组及分阶段恢复位点。Redis、PostgreSQL、MySQL、NGINX 已用真实实例验证。Redis 还可查看命中率、淘汰数及显式关联的客户端调用。Rust 已实测 H2、PostgreSQL、MySQL JDBC 及 SQLite OTLP 的[慢 SQL 指纹和 Span 定位](production-ingest.md#慢-sql-与链路定位)。PostgreSQL、MySQL 可在 SQL 调用与实例指标间双向定位，支持按服务筛选和实例内 P95 排名。可选 [HikariCP 监控](production-ingest.md#hikaricp-连接池监控)将连接获取与 SQL 执行分开计时，已验证超时告警与请求定位。Rust 已用真实实例验证 [PostgreSQL、MySQL 连接数和 MySQL 运行线程峰值告警](../mini-apm/deploy/infra/README.md#database-alerts)，可回到告警窗口反查 SQL。尚未覆盖其他连接池、代理切库与执行计划。 | SkyWalking 的 Redis 面板另有命中率、命令耗时、淘汰和网络指标，慢命令需要另配日志采集。官方目录也覆盖 Kafka、RabbitMQ 等。下一步补充 Redis 命令延迟与网络指标，再验收 Kafka 多节点故障、消费进度停滞及异步链路关联。[Redis 监控](https://skywalking.apache.org/docs/main/v11.1.0/en/setup/backend/backend-redis-monitoring/) · [中间件目录](https://skywalking.apache.org/docs/main/v11.1.0/en/setup/backend/marketplace/) |
| 谁会收到告警，点击后能看到什么？ | 已有错误率、错误数、P95、P99、死锁线程等固定规则，以及确认、恢复和触发窗口。Rust 版已支持 Kafka 消费积压、Redis 实例告警、基础设施缺测规则、窗口回跳和独立 HTTPS Webhook。 | SkyWalking 有基于指标表达式的规则、时间窗口和 Webhook 通知。本机已验证多接收器 HTTPS 路由、维护静默和未确认自动升级。独立转发器已支持[轮值和跨班恢复](../mini-apm/deploy/infra/README.md#on-call-rotations)。仍缺控制台排班管理、外部值班平台验收和通用单项指标缺测判断。[告警规则与通知](https://skywalking.apache.org/docs/main/v11.1.0/en/setup/backend/backend-alarm/) |
| 数据量增长后能否给客户容量承诺？ | Rust + 内嵌 DuckDB 已有单机混合负载和查询基线；Quack 是可选试点。Rust 基础设施列表已按租户在服务端分页，1 万个测试实例的单机查询记录见进度 4.25。 | SkyWalking 的 OAP 与存储分离，默认选项是 BanyanDB，也有其他存储实现。多租户并发查询容量、长时保留、多实例故障切换和双方同机容量对照，仍是 mini-apm 商用验收项。[SkyWalking 存储](https://skywalking.apache.org/docs/main/v11.1.0/en/setup/backend/backend-storage/) |

### 下一阶段的验收顺序

1. **服务与 Pod 关联已通过首轮验收。** 单节点 k3s 上已验证同名重建、历史指标回跳与租户隔离，详见进度 4.24。下一步在目标集群按交付清单部署 DaemonSet，验证 ServiceAccount、节点证书和多节点覆盖。
2. **Redis 告警已通过本机验收。** 真实 Redis 上核对了指标、触发、恢复、窗口回跳、显式关联的客户端 Span 和本机 HTTPS 通知重试，详见进度 4.27。下一步用业务端实际埋点和客户的接收器验证投递。
3. **再做同机 A/B。** 固定 CPU、内存、SSD、采样率和保留期，同一生成器回放 15 万条链路、120 万个 Span，以及相同的 24 小时指标和关联日志。分别记录双方入库确认数、丢弃数、混合写入吞吐与 P95、32 并发查询 P95、峰值 RSS 总和及磁盘占用。区分原始点与聚合查询，记录各自拓扑、存储配置以及不能等价执行的接口。

建议首批试点面向需要自托管、主要运行 Java 服务并使用 Redis 或关系数据库的团队。售前演示用一次真实故障证明从告警到实例、链路和日志能否逐步核对。对要求现成的多集群依赖分析、广泛 MQ 监控或 eBPF 剖析的客户，应将 SkyWalking 列入优先评估范围。[SkyWalking 能力目录](https://skywalking.apache.org/docs/main/v11.1.0/en/setup/backend/marketplace/)
