# 本地待提交作业

此候选仅冻结待提交事实，所有官网操作仍在独立工序。每个作业使用一个
内容绑定的 64 字符小写十六进制 ID，包含：

- `map.zip`：本次使用的原样 ZIP；原 DEM 仅只读导出一次，不复制到作业。
- `request.json`：V1 canonical 原始 UTF-8 请求字节，重试复用同内容和 key。
- `job.json`：`rivalhub-uploader-job/1`，站点 origin、已确认的 active pairing GUID、
  MatchMap修订、源 DEM / ZIP SHA、schema/exporter（包括归档要求的完整 name/version 请求头）、精确请求摘要与长度。

根目录由应用或调用者选择专用的本用户私有应用数据目录；Windows 必须在
本用户 LocalAppData 内，Unix 目录不允许其他用户访问。凭据和一次性配对
代码不写作业文件。active pairing GUID 不等于 pairing intent GUID。

写入在同卷 `.pending-*` 私有目录内完成；文件 flush 后将完整目录重命名到
最终 ID。相同完整作业复用；已存在且损坏的作业保留，禁止覆盖。进程中止
留下的 `.pending-*` 不是已准备作业，也不会被误提交或自动清理。只有该
应用确认不在使用时才可由后续专用维护入口清除。Windows 具备文件 flush
与同卷重命名；突然断电持久性仍待安装与恢复演练。

恢复只核对目录、身份、请求原始字节、ZIP 摘要及清单，不再导出或分析事实。
在实际网站接入之前，再核当前真实配对、目标状态和 revision；任何不一致
要求重新核对，不换 key 盲重试。


`prepare` 由调用者给出明确的本地目录快照、地图、修订与已核 active
pairing ID；输入原 DEM 时另外指定官方 `--exporter`。HTTPS origin 由与认证共用的 Site 解析器验证（仅开发 loopback 可用 HTTP）。配对 ID 仅是关联
标识，不证明已具备网站写权限。

```sh
rivalhub-uploader prepare map.zip --directory catalog.json --map-id ID --revision REV   --job-root JOBS --origin https://example.invalid --active-pairing-id GUID --json
rivalhub-uploader status JOB_ID --job-root JOBS --json
rivalhub-uploader resume JOB_ID --job-root JOBS --json
```

先建立专用 JOBS 根目录（Windows 选本用户 LocalAppData 子目录；Unix 权限 700）。
`status` 和 `resume` 在此候选都只是本机完整性验证，不发送请求，也不会隐式
创建或重新导出作业。
