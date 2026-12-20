# mini-apm · 自托管 APM 与分布式链路追踪

**简体中文** · [English](README.md) · [本地演示](#本地演示) · [OpenTelemetry 接入](docs/production-ingest.md#otlphttp-接入) · [日志中心](#应用日志检索) · [并发压测](#duckdb-并发查询实测)

mini-apm 是面向 **Java、Node.js 和 Python** 的开源应用性能监控工具。一次请求经过多个服务时，可以在同一条时间轴上看清 HTTP 和 SQL 各耗时多久。数据默认写入收集端内嵌的 **DuckDB**，本地演示无需单独部署数据库。

Rust 收集端支持通过 OTLP/HTTP 接收 OpenTelemetry 链路、应用日志和指标。

![Node.js 调用 Spring Boot 订单和库存服务，时间轴展示 3 个服务、8 个 Span 的 HTTP 和 JDBC 耗时](docs/images/distributed-trace-zh.png)

上图是一次真实演示请求。总耗时 **26.9 ms**，其中调用库存服务用了 **21.6 ms**。展开库存服务可以看到两次 JDBC 调用，分别耗时 436 μs 和 1.08 ms。排查这次延迟，可以先看库存服务内 SQL 以外的处理。

## 本地演示

准备 Bash、JDK 17+、Maven 和 curl。构建脚本离线运行，需要本地 Maven 仓库已缓存项目依赖和插件。跨语言示例可选装 Node.js 或 Python 3。请在隔离的开发环境运行，确保 7070 和 8081–8084 端口空闲，停止脚本按端口结束进程。

```bash
git clone https://github.com/majiajue/mini-apm.git
cd mini-apm/mini-apm
MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh
bash scripts/start-all.sh
curl -i 'http://127.0.0.1:8081/api/orders/1?fail=true'
```

**预期返回 HTTP 500。** 等待几秒让探针上报，打开[本地调用链列表](http://127.0.0.1:7070/#traces)，选择 `demo-order` 的失败请求，在「错误」中查看 `IllegalStateException`。这次请求完成了订单查询，随后抛出异常，尚未调用库存服务。

<details>
<summary>查看 Spring Boot 异常堆栈截图</summary>

![订单请求返回 HTTP 500，调用树显示已执行的 SQL，右侧显示 ServletException 及其原因](docs/images/spring-boot-error-zh.png)

</details>

```bash
curl http://127.0.0.1:8083/api/node  # Node.js → 订单 → 库存
curl http://127.0.0.1:8084/api/py    # Python → 订单 → 库存
```

在列表中打开任一成功请求，查看 3 个服务和 8 个 Span。体验结束后在同一目录执行 `bash scripts/stop-all.sh`。[构建、自测与探针配置](mini-apm/README.md)

## 选择收集端

| 使用场景 | 入口 | 可查看的内容 |
| --- | --- | --- |
| 本地运行示例 | [Java Collector · 7070](mini-apm/README.md#快速开始) | 调用链、异常堆栈、JVM 指标、进程 |
| 在团队环境试用 | [Rust Collector · HTTPS 7072](docs/production-ingest.md#rust-collector-试点) | 租户隔离、访问审计、慢 SQL、基础设施与告警 |
| 已有 OpenTelemetry SDK | [Rust Collector · 可选 HTTPS 4318](docs/production-ingest.md#otlphttp-接入) | OTLP/HTTP 链路、应用日志、指标，支持 Protobuf、JSON 和 gzip |

团队试点时，用各租户的查询凭据监控 `GET /api/system/ready`。内嵌库数据盘空间不足时暂停新上报，独立冷盘空间不足时只暂停新归档。接入业务前先演练[磁盘保护](docs/production-ingest.md#磁盘保护和就绪检查)和[停机备份恢复](docs/production-ingest.md#离线备份和恢复)。

## 应用日志检索

在 Rust 收集端打开 `/#logs`，按服务、实例、级别和正文检索 **TRACE 到 FATAL** 的应用日志。启动和后台任务日志也能查到。中文搜索支持分词、增量双字倒排、全部词或任一词匹配、排除短语。

- **采集**。通过 OTLP/HTTP 或 [文件采集脚本](docs/production-ingest.md#从应用日志文件接入) 接入 Logstash JSON Lines。普通文本和多行堆栈使用 `--format text`，也可接入 [Tomcat 访问日志](docs/production-ingest.md#将-tomcat-请求日志接入-7072)。
- **排查**。在「上下文」查看同一实例的相邻消息。带 Trace ID 和 Span ID 的日志可跳到对应调用节点，核对请求日志与异常堆栈。也能从链路反查日志。
- **存储**。内嵌版可联查 DuckDB 热数据和按小时归档的 Parquet 文件，在线刷新分区，按需开启[自动分层和保留周期](docs/production-ingest.md#自动冷热分层与保留周期)。在「系统与存储」查看冷热容量、压缩率采样和归档进度。

## 从故障找到对应的指标

| 排查问题 | 接入与操作 |
| --- | --- |
| Node.js Fetch 或 FastAPI 调用下游后，链路在哪里断开？ | [Fetch、ASGI 和 HTTPX](docs/production-ingest.md#nodejs-fetch-与-python-asgi) |
| 接口变慢时，时间花在等连接还是执行 SQL？ | [HikariCP 连接池](docs/production-ingest.md#hikaricp-连接池监控) · [慢 SQL 指纹与 P95](docs/production-ingest.md#慢-sql-与链路定位) · [MySQL 和 PostgreSQL 告警](mini-apm/deploy/infra/README.md#database-alerts) |
| 应用的堆内存、线程数和请求延迟是否同时升高？ | [JVM 与 HTTP 指标](docs/production-ingest.md#从-java-上报-jvm-与-http-指标) · [Linux 进程关联](mini-apm/deploy/infra/README.md#linux-process-metrics) |
| 哪台主机或哪个 Kubernetes Pod 处理了这次请求？ | [主机、Pod 和 NGINX 采集配置](mini-apm/deploy/infra/README.md) · [磁盘和网络 I/O](mini-apm/deploy/infra/README.md#host-io) · [采集源状态](mini-apm/deploy/infra/README.md#host-data-sources) |
| Kafka 消费积压、Redis 命中率下降，还是监控数据停报？ | [Kafka 消费组](mini-apm/deploy/infra/README.md#kafka-consumer-lag) · [Redis 告警](mini-apm/deploy/infra/README.md#redis-alerts) · [停报检测](mini-apm/deploy/infra/README.md#missing-metrics) |
| 告警应该通知谁，维护窗口怎么处理？ | [分流与静默](mini-apm/deploy/infra/README.md#alert-routing-and-silences) · [值班排班](mini-apm/deploy/infra/README.md#on-call-rotations) · [未确认告警升级](mini-apm/deploy/infra/README.md#escalation-for-unacknowledged-alerts) |

## DuckDB 并发查询实测

### 千万条应用日志持续写入与自动归档

在 macOS arm64 本机 Rust 收集端预置 **1000 万条日志和 100 万条链路**。32 个 HTTPS 客户端查询滚动十小时窗口，同时查询链路及智能异常。独立写入进程上报日志和 Span，每路每秒 10 批，每批 32 行。持续 600 秒，期间在同一内置盘将 300 万条日志转为 Parquet。

| 指标 | 全程 | 归档期间 |
| --- | ---: | ---: |
| 日志批量写入 P95 / P99 | 15.41 / 20.59 ms | 14.29 / 37.90 ms |
| Span 批量写入 P95 / P99 | 15.45 / 20.47 ms | 14.24 / 37.97 ms |
| 链路详情 P95 | 6.21 ms | 7.14 ms |
| 日志检索 P95 | 39.90 ms | 41.86 ms |

1,288,501 次搜索全部成功，平均 **2147 次/秒**。收集端启动、预热、负载和空闲阶段的 RSS 采样峰值为 **466.84 MiB**。写入队列峰值 3，结束时排空，无拒绝或回滚。冷热合并后逐小时行数和聚合哈希一致。

写入延迟从计划发送算到收到回执。每路每分钟 600 批，三次归档分别有 26、27、27 批，归档样本较少，P99 等于最大值。[此前两次长测](docs/progress.md#479-容量保护离线恢复与逐次归档验收2026-12-20)均未通过归档 100 ms 门槛。本轮保持收集端版本不变，将写入和查询压测器分进程，结果仍受硬件与后台负载影响。[复现混合压测](docs/production-ingest.md#固定速率滚动窗口) · [详细验收](docs/progress.md#480-独立定时写入进程与归档尾延迟复测2026-12-20)

### 链路列表与指标

在本机 Rust Collector 中装载 **15 万条链路、120 万个 Span 和 207,360 个指标点**。32 个客户端在持续写入事件时查询不同时间窗。两轮均未合并相同请求。

| 指标 | 第一次 | 第二次 |
| --- | ---: | ---: |
| 链路列表、详情和 1 小时指标混合查询 | 219.01 次/秒 | 218.65 次/秒 |
| 链路列表 P95 | 156.77 ms | 153.79 ms |
| 单独查询 24 小时指标 P95 | 1.55 s | 1.57 s |
| 收集端 RSS 采样峰值 | 599.80 MiB | 659.48 MiB |

以上是单机回环测试，生产容量取决于硬件、并发和查询范围。[复现压测](docs/production-ingest.md#大数据量查询压测) · [验收记录](docs/progress.md#454-滑动时间窗查询离线部署与长测中断核验) · [探针与收集端内存隔离](docs/agent-collector-memory.md) · [架构设计](docs/design.md) · [与 Apache SkyWalking 的功能对比](docs/commercial-roadmap.md#apache-skywalking-1110-专项对比)

遇到接入问题或慢查询，欢迎[提交 Issue](https://github.com/majiajue/mini-apm/issues/new)，附上运行环境、版本、脱敏后的复现步骤和预期结果。

## 智能异常检测

使用内嵌 DuckDB 的 Rust 收集端时，在 7072 打开「智能异常」，选择服务即可对比相近流量下的 P95 延迟和错误率。优先比较过去三天同时段，历史不足时回看前一小时。点击分钟查看异常实例、SQL 指纹和下游服务排名，可从失败链路查看上下游共同报错的调用关系、涉及的服务和实例数，再定位到对应节点和日志。动态告警会确认弱异常，连续两分钟正常后恢复。直接查询已有链路，无需额外部署模型服务。[检测口径与回放步骤](docs/production-ingest.md#adaptive-alerts)

[DuckDB 延迟异常检测实验](docs/duckdb-ml-aiops.md)用分钟级合成数据对比固定阈值、按负载分桶和回归模型。[独立示例](mini-apm/scripts/fixtures/AiopsBaseline.java)默认只用 SQL，可选加载 `ml` 扩展。收集端不加载该扩展，也未开启模型告警。

## 开源与商业授权

项目原创代码和文档按 [GNU AGPL v3.0](LICENSE)（`AGPL-3.0-only`）发布，允许按该许可证自部署及商用。修改后通过网络向用户提供服务时，适用 AGPL 第 13 节的对应源码提供要求。第三方依赖各自适用其许可证。

维护者可提供付费托管、企业部署与支持。需要以单独条款使用项目的企业，可与[维护者](https://github.com/majiajue)洽谈商业授权。单独授权仅涵盖维护者持有版权或获准再授权的部分。
