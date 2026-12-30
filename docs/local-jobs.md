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
留下的 `.pending-*` 不是已准备作业，不会被提交或自动清理。已建立预览所有权
的临时 ZIP 可按下文单独回收。Windows 具备文件 flush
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
不带站点参数的 `status` 和 `resume` 只读取本机完整性及上次保存的远端
状态，不连接网站，也不会隐式创建或重新导出作业。

## 隔离提交与恢复

使用已通过 `pair start/poll` 获得的当前真实 active pairing 绑定，候选网络写入
**仅允许 loopback 隔离服务**；未开启线上写入。手动传给 `prepare` 的 GUID
不能替代系统凭据绑定校验。

```sh
rivalhub-uploader submit JOB_ID --job-root JOBS --site http://127.0.0.1:3000 --isolated --json
rivalhub-uploader resume JOB_ID --job-root JOBS --site http://127.0.0.1:3000 --isolated --json
rivalhub-uploader archive retry JOB_ID --job-root JOBS --site http://127.0.0.1:3000 --isolated --json
```

每个作业通过原生文件锁排除进程间重复写入，`state.json` 原子保存提交前的可能
已发送状态、有效 Evidence 回执及独立归档回执。提交前读取当前目录并核对
目标与 revision，重新检查系统凭据的实际配对。已收到 Evidence 回执后只核对
目录和归档，不重新 POST。无回执的同 Demo hash 不证明本请求成功；只在目录
无其它提交且身份与目标不变时显式按原 key 重试。归档使用已经读入并验证的
同一 ZIP 字节（10MiB网站限额），原导出文件不会再次生成。操作中断后可通过
`status` 读取持久状态，按 `nextAction` 决定下一步；每次显式操作的网络
写入次数有界，不自动无限重试。归档重试只允许已有准确 Evidence 回执的作业。


A definite client-update requirement or permission denial allows an explicit `resume` after recovery with the same active pairing and unchanged target. A definite archive endpoint 404 or permission denial allows `archive retry` only, using the existing Evidence receipt and exact ZIP. Each operation is bounded to three attempts; archive 413 is `ARCHIVE_TOO_LARGE`, not a retryable error.

## 未决请求的复核期限

Evidence 从首次 POST 前写入的持久时间起算，archive-only 从冻结本地作业起算。
满 7 天后，未确认的 Evidence 或尚未确认的归档会显示 `status: "review"`、
`code: "JOB_NEEDS_RECONCILE"` 和 `nextAction: "review"`。缺少起始时间的旧
未决作业或本机时钟早于起始时间时同样要求复核；失败、重新打开和再次尝试不会
刷新起始时间。离线 `status` 只读取，仍返回 0；联网站点操作需要复核时返回 3。

检查原作业和正确网站后，显式运行原 `JOB_ID` 的联机 `resume`，或针对已知
Evidence 回执的 `archive retry`。批处理中对应显式 `resume` / `archive_retry`
行；重跑 `prepare_submit` 或 `submit` 不会续发已过期的作业。联机恢复会重新
核对站点、配对、目标、修订、Demo 哈希和当前回执，且只使用原 key 和原始字节。
过期归档仅在当前网站明确标注没有归档且支持 `current/1` 时才能续发；已存在
归档不等同于收到原文件的回执。期限不删除未决文件，不解除 Evidence 占用，
也不把未确认的作业标为同步。该期限针对原冻结作业；不要以重新导出 DEM
替代复核。归档没有新增跨作业索引，不会把重新生成的不同 ZIP 视为同一作业。


## 本地 ZIP 保留与清理

```sh
rivalhub-uploader cleanup JOB_ID --job-root JOBS --json
rivalhub-uploader cleanup JOB_ID --job-root JOBS --apply --json
```

第一条只预览。第二条只处理指定作业目录内的 `map.zip`：本地记录必须显示
当前 Evidence 已同步，且收到 `current/1` 回执，回执中的 import、ZIP 摘要和
大小必须一致；状态文件最后一次写入满 7 天，且该站点和地图不存在未解除的
提交占用。清理前会锁定作业和同一站点的目标图，并重新核对 ZIP 的实际摘要和大小。
对同一个 JOBS 目录进行写操作时使用同一候选版本。网站仅显示
「已有归档」不能证明它保存的是这份 ZIP。

报告 `rivalhub-uploader-job-cleanup/1` 会给出归档大小、可清理时间（已满足
确定性条件时）及本次移除的字节数。状态包括 `recovery_required`、`within_retention`、
`eligible`、`cleanup_pending` 和 `pruned`。成功清理后，`status` 仍可用
`localArchive: "pruned"` 看历史回执；`resume` 不会再尝试提交这份已收回的 ZIP。
若进程在写入清理标记后中止，`status` 会显示 `cleanup_pending`，再次显式
`--apply` 可完成。没有清理标记却丢失 ZIP 仍属于完整性错误。

清理不访问网站，不修改作业清单、原始请求、回执或提交占用，也不触碰
输入 DEM/ZIP、其他作业或系统临时目录。无法确认的作业不会因时间而清理。
正常返回或取消时，未提交的专用临时目录随操作退出释放；进程被强制终止
留下的 `.pending-*` 目录不会由已确认作业的 `cleanup` 命令扫描或移除。

## 回收一份中断的桌面预览 ZIP

```sh
rivalhub-uploader cleanup-preview .pending-ID --job-root JOBS --json
rivalhub-uploader cleanup-preview .pending-ID --job-root JOBS --apply --json
```

把 `.pending-ID` 换成 JOBS 内要检查的完整目录名。命令只检查这一份，应用时
重新核对。桌面分析结束且导出进程已退出后，应用才记录私有目录和 ZIP 的文件
身份。所有权记录和系统租约使用暂存目录旁的 `.pending-ID.preview-owner.json`
小文件，不占用正在确认的目录句柄。ZIP 和记录至少 10 分钟未写入、系统租约
已释放时，才允许回收 ZIP 的内容。保留最小所有权记录和空 ZIP，重复执行
不会再次计入回收字节；正常确认或取消也保留这份非敏感的小记录（每份不超过
512 字节，不含原始文件名、请求或凭据）。后续可独立验证并限制记录清理范围，
本候选不因清理记录失败而影响确认或取消。报告区分
`active`、`within_retention`、`eligible`、`reclaimed` 和 `preserved`。

未标记的旧目录、导出或分析中断而尚未建立所有权的目录、命令行准备和已有
归档补传的暂存目录，以及出现请求、回执、作业记录、导出器或其他文件的目录
继续保留。若要扩展至导出中断场景，须先证明导出子进程已退出并记录同一 ZIP
的文件身份；只凭文件名、时间或父进程退出无法判定。此命令不触碰原始 DEM/ZIP，
不改变已提交或待对账作业的 7 天规则。
