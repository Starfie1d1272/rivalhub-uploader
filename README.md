# RivalHub Demo Uploader

RivalHub 单图 CS2 Demo 的原生 Rust 上传器，提供命令行工具和 Windows、macOS 桌面端。

支持本地检查和分析 CS2DF ZIP、原始 DEM，及 RivalHub 站点的配对、预检与补档。

## 当前状态

开发中。新一代上传器尚未发布正式安装包，站点相关功能目前用于隔离环境。

## 快速开始

使用 Rust 1.101.0，构建命令行工具：

```sh
cargo build --locked
cargo run --locked -- version --json
cargo run --locked -- schema
cargo run --locked -- inspect "第一张 古堡.zip" --json
cargo run --locked -- analyze "第一张 古堡.zip" --request full --json
```

可执行文件位于 target/debug/，Windows 使用 .exe 后缀。

原始 DEM 使用 [CS2DF 6.2.0](https://github.com/Starfie1d1272/cs2-demo-format/releases/tag/v6.2.0) 原生导出工具分析：

```sh
cargo run --locked -- analyze "match.dem" --exporter /path/to/cs2df --json
```

本地检查与分析无需配对或联网。

## 使用文档

- [桌面端](docs/desktop-candidate.md)
- [批量处理](docs/batch.md)
- [站点预检与本地作业](docs/local-jobs.md)
- [授权声明](LICENSE)
