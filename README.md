# mini-apm

轻量 APM，包含 Java、Node.js、Python 探针，支持调用链、指标、请求日志和应用异常关联。

Java Collector 提供本地开发入口。Rust Collector 在 7072 提供 HTTPS、租户隔离和审计，默认使用内嵌 DuckDB。

- [构建和运行](mini-apm/README.md)
- [部署、证书轮换及压测](docs/production-ingest.md)
- [设计与验收进度](docs/design.md) · [进度](docs/progress.md)

## 开源与商业授权

项目原创代码和文档按 [GNU AGPL v3.0](LICENSE)（`AGPL-3.0-only`）发布，允许按该许可证自部署及商用。修改后通过网络向用户提供服务时，适用 AGPL 第 13 节的对应源码提供要求。第三方依赖各自适用其许可证。

维护者可提供付费托管、企业部署与支持。需要以单独条款使用项目的企业，可与[维护者](https://github.com/majiajue)洽谈商业授权。单独授权仅涵盖维护者持有版权或获准再授权的部分。
