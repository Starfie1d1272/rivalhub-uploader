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

在 Windows 可运行 `target\debug\rivalhub-uploader.exe`，其他平台运行 `target/debug/rivalhub-uploader`。原始 DEM 可以显式选择官方 [CS2DF 6.2.0](https://github.com/Starfie1d1272/cs2-demo-format/releases/tag/v6.2.0) 原生可执行文件，一次导出、分析并清理临时 ZIP：

```sh
rivalhub-uploader exporter /path/to/cs2df --json
rivalhub-uploader analyze "第一张 古堡.dem" --exporter /path/to/cs2df --json
```

Windows 使用官方 `cs2df.exe`，macOS arm64 与 Linux x64 使用官方 `cs2df`。候选按已核官方发布包内二进制 SHA-256 验证；工具不自动下载。导出进程无窗口、无凭据及原始日志输出，超时上限 600 秒。原始 DEM 默认生成包含 `duels.json` 的 research 3.2 ZIP（压缩等级 3），保留旧上传器的完整研究归档；DAK 分析仍只读取 11 条事实流，并核原 DEM 摘要。已有 ZIP 保留原字节。性能测量见 [单图候选基准](docs/native-single-map-benchmark.md)。本地 ZIP 大小上限由官方 reader 提供，通过 `schema` 查看；它不等于网站归档限制。

`inspect` 返回清单和流状态；`analyze` 请求单图事实，默认 `full`，也支持 `combat`。JSON 输出为一个 `rivalhub-uploader-result/1` 对象，DAK 报告保留自己的 `resultSchema`。退出码：0 完成请求，2 参数或输入错误，3 请求全量但只能得到局部事实，4 原始 DEM 导出超时，6 内部或输出错误。显式 `--help` 输出普通文本。以上命令无需配对或网络。

## 隔离站点预检与补档

实时 `prepare` 只读取当前配对可见的目录，需要明确指定地图 ID 和 revision：

```sh
rivalhub-uploader prepare "match.dem" --exporter /path/to/cs2df --site http://127.0.0.1:3000 --map-id MAP_ID --revision REV --job-root /private/jobs --isolated --json
rivalhub-uploader archive retry JOB_ID --job-root /private/jobs --site http://127.0.0.1:3000 --isolated --json
```

The candidate requires the negotiated current/1 archive precondition and its explicit server acknowledgement for archive PUTs.

所选地图唯一命中相同 Demo 且归档存在时，直接返回网站状态，不重新导出。如果网站给出当前 import ID 并明确缺少归档，预检只冻结 ZIP 及当前导入身份。补档时再次检查地图、revision、import ID 和 Demo hash，只上传 ZIP。网站的归档存在标记不是对本地 ZIP 字节的回执。目标、归档状态或 hash 归属无法确认时，转为复核。没有现有导入的文件仍走 Evidence 作业。

## 开发阶段

依据：[SPEC-020](https://github.com/Starfie1d1272/spec/blob/main/specs/SPEC-020-dak-toolchain-and-studio-rebuild.md) · [SPEC-021](https://github.com/Starfie1d1272/spec/blob/main/specs/SPEC-021-dak-single-map-facts-and-uploader.md)。

现阶段在私有仓锁定 DAK Git 候选，沿用其 CS2DF reader 与 Toolkit Game Data 快照。正式分发切换至正式发行依赖，并按 SPEC-021 的联调、签名和升级验收单独批准。现阶段不发布应用，也不向网站提交。

候选 CI 跨私仓读取使用仅限 DAK 的只读部署键；切换正式依赖时删除本仓 `DAK_CANDIDATE_READ_KEY` 与 DAK 中的 `rivalhub-uploader candidate CI (read only)`。

For isolated serial jobs, see [NDJSON batches and cancellation](docs/batch.md).

For the optional loopback-only GUI, see [the desktop candidate](docs/desktop-candidate.md).
