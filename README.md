# mini-apm · 自托管 APM 与分布式链路追踪

mini-apm 是一个开源的应用性能监控（APM）工具。遇到一次 HTTP 500，可以从请求找到跨服务调用链，再按 Trace ID 和 Span ID 对照请求日志、异常堆栈和应用 ERROR 日志。项目提供 Java、Node.js 和 Python 探针，采集数据默认保存在收集端的内嵌 DuckDB 中。

mini-apm is a self-hosted application performance monitoring (APM) tool for Java, Node.js and Python. Its Rust collector accepts OpenTelemetry traces, logs and metrics over OTLP/HTTP. Explore distributed traces, correlate application errors with request logs, and inspect JVM and HTTP metrics in the web console.

## 在本地追踪一次请求

完整演示使用 Bash、JDK 17+ 和 Maven。构建脚本从本地 Maven 缓存读取依赖和插件；跨语言演示还需要 Node.js 或 Python 3。从仓库根目录运行：

```bash
cd mini-apm
bash scripts/build.sh
bash scripts/start-all.sh

curl -i 'http://127.0.0.1:8081/api/orders/1?fail=1'
```

请求应返回 HTTP 500。打开本机 `http://127.0.0.1:7070/`，在链路列表中找到 `demo-order` 的失败请求，进入详情查看 HTTP 状态码和异常栈。再访问 `http://127.0.0.1:8083/api/node`，可以跟踪 Node.js → Java 订单服务 → Java 库存服务的调用。体验结束后，在同一目录运行 `bash scripts/stop-all.sh`。[构建与运行指南](mini-apm/README.md)

## 接入自己的应用

| 想解决的问题 | 项目入口 |
| --- | --- |
| 查看 Spring Boot 的 HTTP 和 JDBC 调用，或跟踪 Node.js、Python 到 Java 的跨服务请求 | [Java、Node.js、Python 探针与演示](mini-apm/README.md#快速开始) |
| 已有 OpenTelemetry SDK，想将链路、关联日志和指标写入 DuckDB | [Rust Collector 的 OTLP/HTTP 接入，支持 Protobuf、JSON 和 gzip](docs/production-ingest.md#otlphttp-接入) |
| 对照 JVM 堆内存、线程和 HTTP 请求量，查看请求耗时分布 | [上报 JVM 与 HTTP 指标](docs/production-ingest.md#从-java-上报-jvm-与-http-指标) |
| 在一次失败请求的链路详情中对照访问日志和脱敏后的应用错误 | [Tomcat 请求日志](docs/production-ingest.md#将-tomcat-请求日志接入-7072) · [应用 ERROR 日志](docs/production-ingest.md#将应用-error-日志接入-7072) |
| 部署启用 HTTPS、租户隔离和审计的 7072 收集端，测量并发查询的 P95 和内存峰值 | [Rust Collector 部署](docs/production-ingest.md#rust-collector-试点) · [DuckDB 并发查询压测](docs/production-ingest.md#大数据量查询压测) |

架构、接口和已完成的端到端验证记录在[总体设计](docs/design.md)和[验收进度](docs/progress.md)。

## 开源与商业授权

项目原创代码和文档按 [GNU AGPL v3.0](LICENSE)（`AGPL-3.0-only`）发布，允许按该许可证自部署及商用。修改后通过网络向用户提供服务时，适用 AGPL 第 13 节的对应源码提供要求。第三方依赖各自适用其许可证。

维护者可提供付费托管、企业部署与支持。需要以单独条款使用项目的企业，可与[维护者](https://github.com/majiajue)洽谈商业授权。单独授权仅涵盖维护者持有版权或获准再授权的部分。
