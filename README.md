# RivalHub Demo Uploader

RivalHub 单图 Demo 的原生 Rust 上传器。CLI 与后续桌面界面共用应用服务。

## 本地分析

使用 Rust 1.101.0，在拥有新版 DAK 私有仓读取权限的环境中构建：

```sh
cargo build --locked
rivalhub-uploader version --json
rivalhub-uploader schema
rivalhub-uploader inspect "第一张 古堡.zip" --json
rivalhub-uploader analyze "第一张 古堡.zip" --request full --json
```

在 Windows 可运行 `target\debug\rivalhub-uploader.exe`，其他平台运行 `target/debug/rivalhub-uploader`。原始 DEM 先通过官方 CS2DF 导出器转为 ZIP。本地 ZIP 大小上限由官方 reader 提供，通过 `schema` 查看；它不等于网站归档限制。

`inspect` 返回清单和流状态；`analyze` 请求单图事实，默认 `full`，也支持 `combat`。JSON 输出为一个 `rivalhub-uploader-result/1` 对象，DAK 报告保留自己的 `resultSchema`。退出码：0 完成请求，2 参数或输入错误，3 请求全量但只能得到局部事实，6 输出错误。显式 `--help` 输出普通文本。以上命令无需配对或网络。

## 开发阶段

依据：[SPEC-020](https://github.com/Starfie1d1272/spec/blob/main/specs/SPEC-020-dak-toolchain-and-studio-rebuild.md) · [SPEC-021](https://github.com/Starfie1d1272/spec/blob/main/specs/SPEC-021-dak-single-map-facts-and-uploader.md)。

现阶段在私有仓锁定 DAK Git 候选，沿用其 CS2DF reader 与 Toolkit Game Data 快照。正式分发切换至正式发行依赖，并按 SPEC-021 的联调、签名和升级验收单独批准。现阶段不发布应用，也不向网站提交。

候选 CI 跨私仓读取使用仅限 DAK 的只读部署键；切换正式依赖时删除本仓 `DAK_CANDIDATE_READ_KEY` 与 DAK 中的 `rivalhub-uploader candidate CI (read only)`。
