# mini-APM 商业能力对标与路线图

日期 2026-12-10。基于本机源码、已有真实请求验收和厂商公开文档。建议首发范围为单客户、单实例、可离线交付的 Java 应用性能监控，保留 Node.js 和 Python 演示已验证的跨语言能力。试点的服务数量、持续流量、留存周期和支持矩阵以目标客户环境为准。

## 当前能力与差距

| 场景 | mini-APM 当前能力 | 商业产品参照与差距 |
|---|---|---|
| 收集与追踪 | 三语言探针、W3C `traceparent`、HTTP/JDBC、调用树、瀑布、Call Map、历史查询。两条跨语言演示链各验证过 8 个 span。 | Bonree ONE 公开覆盖更广的语言、框架和中间件。我们的 Java 点位集中于 Jakarta Servlet、特定 JDBC 驱动及 `HttpURLConnection`，真实演示的数据库为 H2。先补目标客户的 HTTP 客户端、数据库驱动及线程池上下文传播，之后再扩展消息队列、缓存和其他语言。[Bonree ONE APM](https://cn.bonree.com/s/apm) |
| 应用和接口 | 总览有 RED（请求量、错误率、耗时）、慢接口、慢 SQL、错误排行和服务拓扑。 | Datadog 将接口、版本发布、错误组及相关链路放在服务详情页。我们缺统一的服务／环境／版本／归属模型、接口详情、发布事件和版本对比。[Datadog 服务详情](https://docs.datadoghq.com/tracing/services/service_page/) |
| 指标可信度 | 总览和请求型告警按已入库的 `traces` 行统计；Java 当前按各服务的入口结束时独立决定保留，慢请求及错误优先保留。 | 降低采样率会改变请求指标口径，跨服务也可能只保留部分链路。Datadog 的原生 Trace Metrics 按全流量计算，OpenTelemetry SDK 采样可能改变口径。需要独立于链路留存的请求计数、错误计数和耗时直方图，并按完整链路验证采样一致性。[Datadog Trace Metrics](https://docs.datadoghq.com/tracing/metrics/metrics_namespace/) · [OpenTelemetry Sampling](https://opentelemetry.io/docs/concepts/sampling/) |
| 故障定位 | 已有链路到指标跳转、错误排行和 Java 异常栈采集。 | 缺关联日志、错误指纹与生命周期、发布变更关联。成熟平台可通过服务、版本和 traceId 下钻日志。Dynatrace 还结合拓扑、事务和代码证据归并异常并分析影响范围。[Datadog 日志与链路](https://docs.datadoghq.com/tracing/other_telemetry/connect_logs_and_traces/) · [Dynatrace 根因分析](https://docs.dynatrace.com/latest/intelligence/root-cause-analysis-concepts) |
| 告警值班 | 规则、重复抑制、确认、恢复、关闭和证据跳转已在本地验证。 | 缺通知送达、重试与投递历史、维护静默、负责人路由、无数据规则及 SLO。先让故障能到达值班人、可追踪送达结果，再做错误预算和消耗率告警。[Bonree ONE 告警组件](https://one.bonree.com/docs/whatnew/2024release/) · [Datadog SLO 告警](https://docs.datadoghq.com/monitors/types/slo/) |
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
