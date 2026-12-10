# mini-apm

轻量 APM，包含 Java、Node.js、Python 探针，支持调用链、指标、请求日志和应用异常关联。

Java Collector 提供本地开发入口。Rust Collector 在 7072 提供 HTTPS、租户隔离和审计，默认使用内嵌 DuckDB。

- [构建和运行](mini-apm/README.md)
- [部署、证书轮换及压测](docs/production-ingest.md)
- [设计与验收进度](docs/design.md) · [进度](docs/progress.md)
