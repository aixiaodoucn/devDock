# 从 MCP 客户端管理 SCM 项目、操作后端仓库及查询生产数据

Dev Dock 桌面端提供可选的本机 HTTP MCP 服务。它不调用模型、不把 SCM 密码或 Cookie 交给客户端。**工具返回的日志片段会进入 AI 会话，可能被发送到模型服务商。** 只在组织允许、已取得相应授权时启用。内置规则可以隐藏部分敏感行，但不能保证识别所有业务数据。

**环境：生产 · SCM。** 三个日志工具只用于生产环境，结果中的 `environment: "production"`、`source: "scm"` 标记的是此通道，不是对域名的自动鉴定。测试日志从跳板机查询，当前未接入；不要用生产结果代替测试结果。

在桌面端打开 **偏好设置 → MCP 服务 → 工具目录**，可以浏览项目 SCM、后端 Git、生产日志和生产 SQLPad 工具的用途、参数和示例，或复制工具名与提问示例。目录和 `tools/list` 共用后端定义；无需启动服务或登录 SCM，浏览不会调用日志工具。本机监听状态不代表 SCM 会话有效或某个 AI 客户端已连接。

## 项目 SCM 与后端 Git

在 **偏好设置 → MCP 服务 → 连接与权限 → 项目 SCM 登录** 登录项目站点，然后启用本机 MCP 服务并让客户端重连。无需登录生产日志 SCM 或 SQLPad。只向受信任的客户端开放服务：SCM 选项、项目详情和 Git 计划会进入调用方的会话。

| 工具 | 用途 |
| --- | --- |
| `scm_project_modules` | 按 `projectId` 只读查询模块名称、SCM Git ID 和实际分支，不返回仓库地址或负责人。 |
| `scm_project_options` | 不传项目 ID 时读取创建表单选项；传 `projectId` 时读取可编辑字段、负责人、已关联模块及 `revision`。 |
| `scm_create_project` | 使用选项中的实际值创建项目。 |
| `scm_update_project` | 按 `projectId` 和最新 `revision` 增量修改：`changes` 改字段，`addModuleIds` 添加关联，`removeModuleIds` 解除关联。可组合，未指定的内容保持原样。 |
| `scm_remove_project_module` | 使用 `projectId`、`moduleId`、`revision` 解除一个已有模块的关联，不删除 SCM 项目、本地目录或 Git 仓库。 |
| `backend_git_prepare` | 按 DevDock 本机后端项目名准备批量 Git 操作。预检可能 fetch，因此先确认仓库范围。 |
| `backend_git_execute` | 指定同一 `projectName` 和预检返回的 `planId` 执行计划，不弹桌面审批。 |
| `backend_git_state` | 按 `projectName` 和 `planId` 查看任务进度，获取暂停仓库的 `repoId`。 |
| `backend_git_pom_conflicts` | 只读查看暂停合并的 POM 冲突块、可识别的两侧版本和快照 `revision`，供 AI 提供建议。 |
| `backend_git_resolve_pom` | 用户确认后，使用同一 `revision` 提交逐块选择；仅允许原计划不推送时调用。 |

**修改 SCM 项目：** 先用 `scm_project_options` 读取目标项目的版本和候选 ID，再调用一次 `scm_update_project`。例如，把模块 `8` 换成 `7`，不改项目其他内容：

```json
{"projectId":"123","revision":"<读取到的 revision>","addModuleIds":["7"],"removeModuleIds":["8"]}
```

只增或只删时，省略另一组，不传空数组。只改字段时，例如 `"changes":{"name":"新名称","details":""}`，会重命名并清空说明。可修改 `name`、`details`、`branchSuffix`、`projectType`、`user` 和 `authors`；单独传 `user` 会将该账号设为主负责人，保留其他负责人；传 `authors` 表示完整负责人列表，首项为主负责人。模块变更不是整个关联清单，不可在两组里传同一 ID。

替换不是事务：先添加，后解除，并回读核对。成功返回 `projectId`、`status: "updated"` 和最终 `revision`。版本冲突、部分成功或结果未知时，请重新读取项目状态，不要重复提交原请求。旧的 MCP 更新参数 `input` 和顶层 `authors` 不再接受，升级后请重连以刷新工具定义；桌面表单不受影响。在受信任的客户端中，可按需仅授权项目查询和 `scm_update_project`，无需为替换额外授权独立解除工具；更新权限覆盖该账号可修改的项目与字段，是否提示由客户端决定。

例如：“把后端项目「订单服务」中 SCM 项目 `123` 涉及的仓库切换到开发分支，不推送。”客户端先以 `{"projectName":"订单服务","operation":"switch-dev","scmProjectId":"123"}` 请求预检，再用计划 ID 请求执行。**项目名指本机 DevDock 后端项目，SCM 项目 ID 指远端需求项目**，不是仓库路径或分支名。本机名称缺失或重名时不会猜测目标。其他批量操作包含切到测试或 master 分支、合并到测试分支、推送开发分支及拉取当前分支。

创建项目、更新项目和解除模块关联会使用当前项目 SCM 登录会话直接执行。是否在调用前提示确认，由 Claude Code 等客户端的工具权限设置决定。开发版 `devDock-dev` 和正式版 `devDock` 的 Git 预检和执行同样由客户端授权，不弹 DevDock 审批。执行仍需预检返回的有效计划 ID。若写入已发出但未收到明确结果，请先回 SCM 或查看批次状态核对，不要直接重试。

**用 AI 辅助解决 POM 冲突：** 合并暂停后先用 `backend_git_state` 找到 `repoId`，再用 `backend_git_pom_conflicts` 读取冲突。Claude Code 应先列出建议采用的一侧和对应版本，等用户确认后，才对同一 `projectName`、`planId`、`repositoryId` 和 `revision` 调用 `backend_git_resolve_pom`，一次为所有可处理的块提交 `{path, line, side}`，其中 `side` 是 `test` 或 `development`。不会整份覆盖 POM，也不会改动不在冲突块里的版本。处理请求被受理后，用 `backend_git_state` 查看结果；若冲突已解决，原批次会继续执行尚未处理的仓库。不推送，也不自动处理其他文件冲突。

桌面后端工作台的「推送测试分支」独立于合并：选择测试 SCM 项目和仓库，预检后确认即可将已配置的本地测试分支推送到对应远端同名分支，不用切换当前分支。不是强制推送；远端领先或分叉会拒绝。

### 测试项目编译部署

桌面后端工作台的「编译部署」使用测试 SCM 项目的模块，不要求绑定本地仓库。默认每个模块单独一批；「与上一批并行」合并批次。点击「开始编译部署」后，DevDock 先在后台预检并锁定分支和环境；预检通过后直接提交任务并显示执行状态，不再弹出确认页。保持 DevDock 运行即可关闭弹框；重新打开可查看最近任务。任务和日志不是跨重启的历史记录，退出前请核对仍在运行的远端操作。

**本机部署例外：** 对于必须通过专用流程发布的项目，可在当前用户的系统配置目录（`dirs::config_dir()`）下创建 `DevDock/scm-deploy-policy.json`。macOS 完整路径为 `~/Library/Application Support/DevDock/scm-deploy-policy.json`。文件保存在仓库外，开发版和正式版共用。示例：

```json
{
  "blockedProjects": [
    { "host": "scm.example.invalid", "projectId": "123" }
  ]
}
```

站点主机名与项目 ID 同时匹配时，DevDock 禁止该项目自动部署，不影响其他站点的同编号项目。文件不存在表示没有本机禁用规则；文件存在但无效时，DevDock 会阻止新部署，避免忽略保护。更改规则不会撤销已经启动的远端操作。

MCP 与弹框共用同一队列。选择「编译并部署」时，弹框分别显示编译和部署状态；SCM 明确返回编译失败时，显示原因和可用的日志入口，不再继续轮询该阶段。点击「刷新状态」会请求正在轮询的模块立即重读 SCM 日志，不会重新提交编译或部署。普通编译或部署日志持续读取失败时，模块转为「待人工核实」，可打开该阶段的 SCM 日志入口；日志列表里的其他运行结果不会被用来自动判定本次成功。失败模块会暂停后续批次；处理原因后可以重试该模块，也可以在 SCM 核实模块的全部计划操作已经完成后选择「人工确认已完成」。不想继续时可以取消部署：DevDock 停止本地队列并允许新建计划，不会撤回已发给 SCM 的操作，重跑前请核对 SCM 状态。

1. `scm_deploy_prepare` 只读准备。例如 `{"projectId":"9081","batches":[[{"moduleName":"pos-job-center-api","action":"maven"}],[{"moduleName":"pos-job-center","action":"compile-release"},{"moduleName":"product-admin","action":"compile-release"}]]}`。可选动作：`compile`、`release`、`compile-release`、`maven`；仅支持页面明确提供的操作。最多 32 个模块，每批最多 4 个。
2. `scm_deploy_execute` 接收 `planId`，开发版 `devDock-dev` 和正式版 `devDock` 都会直接执行已预检的计划并返回 `taskId`，不会弹出桌面审批。仅向受信任客户端开放服务，调用授权由客户端控制。同批模块并行，全部成功或人工确认已完成后才开始下一批；失败不自动重试。Maven 从提交前记录的固定日志偏移开始读取，匹配项目、模块和分支后，只有同一轮出现 `errno:0` 和 `deploy success` 才自动确认成功。遇到下一轮启动仍缺少本轮结果、无法读取提交前偏移或连续 120 秒没有新日志时，暂停队列并等待在弹框中核实。
3. `scm_deploy_status` 接收 `taskId`，查看各模块的阶段、状态和日志列表地址（如有）。`blocked` 表示等待处理失败模块，`cancelled` 表示本地队列已取消。Maven 单次日志响应超过 2 MiB 时，DevDock 用 8 MiB 上限从同一偏移补读一次；若仍超限，停止自动读取，标记为待人工核实并提供 SCM 项目页地址（`projectUrl`），不会重新触发发布。
4. `scm_export_task_log` 例：`{"taskId":"<任务 ID>","moduleName":"pos-job-center","stage":"release"}`。阶段为 `compile`、`release` 或 `maven`。返回本机私有临时文件的 `filePath`，不返回 Cookie 或日志正文。普通任务可按本次运行标识补读；Maven 仅导出运行时采集的快照。每阶段保留最近约 128 KiB，内置脱敏不能替代人工审阅。可在失败行复制地址或导出分析提示，再按需交给本机 AI 客户端。

## 本机凭据与升级

后端 SCM、日志 SCM、SQLPad 和 MCP 桥接各使用独立文件，位于当前用户的应用数据目录 `private-credentials/`，不进入工作台配置导出。macOS 下开发版和正式版的父目录分别是 `~/Library/Application Support/cn.aixiaodou.devdock.dev/` 和 `~/Library/Application Support/cn.aixiaodou.devdock/`；Windows 使用当前用户的 LocalAppData。普通会话文件依赖系统文件权限保护，同一用户运行的程序仍可能读取。SQLPad 的「记住密码」另用系统凭据保护，不把明文密码写入这些文件。请勿分享或同步此目录。

升级不会读取、迁移或删除旧钥匙串条目。首次使用新版请重新登录需要的站点，并按需勾选「记住登录」；MCP 桥接凭据在重新启用服务时生成，不需要为了迁移凭据重新注册客户端。

## 生产数据库 · SQLPad

在「连接与权限」中登录生产 SQLPad，勾选允许 MCP 访问的 MySQL 或 PostgreSQL 连接，并从中指定一个默认连接。请先确认每个连接在数据库端都只有只读权限。可以清空选择以停止数据库查询。旧版已选连接会迁移为唯一允许连接和默认连接。移除默认连接且仍保留其他连接时，必须明确指定新默认连接才能保存。SQLPad 不复用 SCM 凭据，不需要先登录日志 SCM。登录时可勾选「在此设备上记住登录」（默认关闭）：本机私有存储保存 SQLPad 站点、登录邮箱、会话 Cookie 和已确认的只读连接，仅勾选此项不会保存密码。另可主动勾选「记住密码」：应用使用系统凭据保护保存密码，会话过期时使用同一站点和账号自动重新登录；不会恢复免审批授权。重启后打开连接设置会验证会话，并在连接仍对当前账号可见且名称、驱动未变时恢复选择；免审批授权不会恢复。退出 SQLPad 会清除已记住的会话和密码。已注册的客户端重连即可发现以下工具：

- `prod_db_list_connections`：无参数，只返回已授权连接的 `id`、`name` 和 `isDefault`，不列出账号可见但未授权的连接。
- `prod_db_describe_table`：提供 `table`，可选 `schema`，按列顺序返回表的所有列名和数据类型，不读业务行。
- `prod_db_query_readonly`：提供 `table`，普通明细查询还需指定 `columns`（1 至 10 个，忽略大小写后不能重复），可选 `schema` 和 `limit`（正整数，省略时生成的 SQL 不加 `LIMIT`）。如需过滤，可沿用 `filter: {column,value}` 做单列等值匹配，或传非空数组 `filters`，各项按 AND 组合。每项必填 `column` 和 `value`，可选 `op`，取值为 `eq`、`ne`、`gt`、`gte`、`lt`、`lte`，默认 `eq`。`filter` 和 `filters` 互斥。不接受自由 SQL 或跨表关联。显式指定 `limit` 时，返回行数达到该值仍可能有更多匹配行。

分组或聚合时可省略 `columns`。`groupBy` 是非空列名数组，忽略大小写后不能重复。单独传 `groupBy` 会返回不同的分组键组合。若显式传 `columns`，其列名集合必须等于 `groupBy`。`aggregates` 是非空数组，每项必填 `fn` 和输出别名 `alias`。`fn` 支持 `count`、`sum`、`avg`、`min`、`max`。仅 `count` 可省略 `column`，此时按 `COUNT(*)` 统计行数。`column` 与 `alias` 均为标识符。输出别名与其他别名、分组键不能重名（忽略大小写）。分组键与聚合列合计最多 10 列。

例如，按订单状态统计订单数和总金额时，可传以下参数：

```json
{
  "table": "example_orders",
  "groupBy": ["status"],
  "aggregates": [
    { "fn": "count", "alias": "order_count" },
    { "fn": "sum", "column": "amount", "alias": "total_amount" }
  ]
}
```

表结构和数据查询都接受可选 `connectionId`：不传则使用桌面设置的默认连接；传入则只查询该授权连接，不更改默认库。显式 ID 未授权或已撤销时直接报错；省略 ID 且没有默认库时也会报错，不猜测或回退。成功结果会标出实际的 `connectionId` 和 `connectionName`。比如先调用 `prod_db_list_connections` 找到订单库的 ID，再以 `{"connectionId":"<订单库 ID>","table":"example_orders"}` 调用 `prod_db_describe_table`。

两个查询工具的结果都受传输容量限制。结果过大时请求会报错；SQLPad 标记 `incomplete: true` 时返回 `DB_INCOMPLETE` 错误，不返回部分数据。

例如：“在已选生产 SQLPad 只读连接上查看 `example_orders` 的表结构，不读取业务行。”默认情况下，Dev Dock 主窗口会展示站点、连接名和实际生成的 SQL；只有本次确认才会执行，拒绝或 60 秒未确认不会执行。无论一个或多个库，如在「连接与权限 → SQLPad 登录」主动勾选「已选库免审批」，这两个工具会直接执行并照常记录；切换连接、退出登录或重启应用后需重新开启。此开关不改变 AI 客户端自己的授权设置。查询结果会进入发起请求的 AI 会话，应先确认所选列允许分享。SQLPad 可能依照站点配置留存查询审计或缓存。会话过期时，仅已记住密码的账号会尝试自动重新登录；密码被拒绝时需手动登录。不会因重新登录而自动再次提交已发出的查询。测试数据库不走此通道。

在 **偏好设置 → MCP 服务 → SQLPad 执行记录** 可设置本机 SQLPad 历史保留条数（1–10000，默认 100）。列表只加载摘要，展开单条时才读取实际 SQL 和结果。可删除单条或清空全部；降低上限时立即淘汰较早记录，清空不会重置保留设置。旧版历史首次访问时自动迁移，成功后删除旧文件。结果只包含工具允许返回的列，不保存登录凭据或上游原始响应。SQL 中的筛选值和返回的业务数据会以明文保存在本机应用数据目录。未通过审批的请求不会执行，也不会写入执行记录。

在记录右侧点击 **重新执行**，会在当前已登录的原 SQLPad 连接上重新查询，结果插入原记录下方，原结果保持不变。手动点击只授权这一次查询，不会开启 MCP 免审批。旧版记录未保存只读参数和连接 ID，只能查看。

## SCM 查询与变更记录

在 **偏好设置 → MCP 服务** 中，「SCM 生产日志查询」和「SCM 项目变更」各自管理本机历史，默认保留最近 100 条，可独立设置为 1–10000 条。降低上限会立即移除最旧的记录；可删除单条记录，也可清空当前页签，清空后保留设置不变，不影响其他页签或 SCM 上的实际项目和日志。

列表默认收起。项目变更摘要在操作来源右侧显示项目 ID 和操作时确认的名称，日志查询摘要显示模块 ID 和名称；点击摘要行才加载该条详情，再点收起。已有记录保留，未记录的名称不会用当前名称回填。

- **SCM 生产日志查询**：记录单实例搜索和日志扫描。单实例的「返回行数」指实际取回的行数，不是整份文件的命中总数；扫描的「匹配行数」只统计成功实例，需结合覆盖情况判断。摘要显示查询关键词；展开详情可查看本次实际返回的匹配日志，不保存全部命中行，也不重新查询生产环境。每条记录最多保存 128 KiB 的日志正文，达到上限会标明本机截断；只计数时没有正文。关键词及日志样本可能含业务数据，以明文保存在本机历史目录，可按需删除。旧记录未保存的关键词和正文不会回填。「查看实例清单」优先显示查询当时的实例 IP，并单列失败实例的 IP，方便定位机器。地址只作为本机历史详情保存，不会作为新的 MCP 参数或返回字段；缺少 IP 的记录仍显示实例 ID。仅定位模块不会产生查询记录。
- **SCM 项目变更**：记录通过工作台或 MCP 发起的项目创建、编辑和解除模块关联。新记录优先显示解除关联时的完整模块名称；编辑记录按字段列出已确认的修改前、修改后值，包括模块关联的变化。未变化的字段不列入差异，旧记录缺少名称或旧值时仍显示原摘要。差异保存在本机历史文件，可能包含项目说明和负责人信息，不会作为 MCP 调用结果返回。部分成功或结果未知时，只列已确认的差异，其余请回 SCM 核对，不要直接重试。查看表单和模块列表不产生变更记录。

## 推荐：从 Dev Dock 配置客户端，不需要 Python

1. 打开桌面端**偏好设置 → MCP 服务 → 连接与权限 → 日志 SCM 登录**，填写日志站点的 HTTPS 根地址（不是日志页面完整 URL）并登录，再启用「本机 MCP 服务」。勾选「记住登录」才会把日志 Cookie 放进本机私有存储的独立条目，不保存密码。查询只使用日志站点的 Cookie，不会回退到后端工作台的登录。后端仓库已保存的模块名用来匹配日志站点的实际模块，不跨域复用数字 ID。切换或退出日志账号会停用 MCP；切换普通后端账号不会。桥接地址和专用令牌保存在 Dev Dock 的本地凭据中，与两个 SCM 登录分别存储。
2. Claude Code / Codex CLI：在对应客户端行点击注册，使用客户端自己的用户级 MCP 配置。注册项只指定本机 Dev Dock 程序及 `--log-mcp-stdio` 参数，不含 Cookie、令牌或动态端口。工作台记住服务启停状态：启用后正常退出，下次打开会在有有效项目 SCM 会话、日志 SCM 会话或已选 SQLPad 连接时恢复监听并生成新令牌；手动停用、退出或切换日志账号后不会自动启动。旧版未保存状态，升级后需手动启用一次。如果移动了 Dev Dock 程序，需要更新注册项。
3. 在客户端打开新会话或重连，确认日志工具可用。「已配置」只表示存在对应注册项，不表示客户端已在线、已授权或服务已启动。Dev Dock 必须保持运行。停用服务与移除某一客户端的注册是两个独立操作。
4. 如已注册旧版项目级 HTTP 服务，客户端可能优先使用它。在对应仓库用客户端的 MCP 设置检查来源，只移除确认不再使用的旧项。不要覆盖已有的同名服务。

### CodeBuddy / WorkBuddy：使用客户端自己的 MCP 编辑器

旧版客户端条目 `devdock-logs`（开发版为 `devdock-logs-dev`）需要重新注册。先注册 `devDock`（开发版为 `devDock-dev`），确认连接成功后再从客户端移除对应的旧条目。

在 Dev Dock 的本机 MCP 服务卡片展开通用 stdio 配置并复制，**只合并 `mcpServers` 下新增的那一项**，不要覆盖已有配置。这种接入不会由 Dev Dock 直接写入第三方桌面客户端的配置文件。

- **CodeBuddy IDE**：进入 [CodeBuddy Settings → MCP → Add MCP](https://www.workbuddy.cn/docs/ide/User-guide/MCP)，合并配置并保存。
- **WorkBuddy**：进入[插件 → MCP 服务器 → 配置 MCP](https://www.codebuddy.cn/docs/workbuddy/From-Beginner-to-Expert-Guide/Function-Description/MCP-Guide)；不同版本也可能显示为「自定义连接器 → 添加 MCP」。此入口支持 JSON；具体版本对本地 stdio 的支持请在客户端确认。如果只支持远程 HTTP，请使用下方的本机 HTTP 地址和 Authorization 请求头（客户端需支持自定义请求头）。

## 兼容方式：手动配置 HTTP（非一键接入所必需）

1. 确认后端仓库已保存模块映射，在偏好设置中登录独立的日志 SCM。尽量从对应子仓库的根目录运行 Claude Code。
2. 在偏好设置中启用本机 MCP 服务。地址只监听本机；一次启用可访问当前账号有权查询且在工作台中有已保存映射的模块，**不限于当前打开的项目**。
3. 在自己的 MCP 客户端中添加类型为 `http` 的服务，URL 使用界面显示的完整地址，请求头为 `Authorization: Bearer <本次令牌>`。只使用本机私有配置，不要选择可提交的项目共享配置，不要粘贴到对话、工单、截图或命令历史中。

   最后的 `-` 表示从管道读取 JSON；直接在终端运行 `add-json … -` 不会进入交互输入。以下是 macOS/Linux 的输入方式：在对应仓库的私人终端运行整段命令（需要 Python 3）。按提示分别粘贴地址和令牌，令牌输入不会回显。`local` 是本机当前项目范围，不会生成仓库共享的 `.mcp.json`，但客户端本地配置仍须按凭据管理。

   ```sh
   python3 -c '
   import getpass, json, re, subprocess
   url = input("Dev Dock 服务地址：").strip()
   if not re.fullmatch(r"http://127\.0\.0\.1:[0-9]+/mcp", url):
       raise SystemExit("请使用 Dev Dock 显示的完整本机地址")
   token = getpass.getpass("本次令牌（只粘贴令牌，不含 Bearer）：").strip()
   if not re.fullmatch(r"[0-9a-f]{64}", token):
       raise SystemExit("令牌格式不正确，请重新复制")
   config = {"type": "http", "url": url, "headers": {"Authorization": "Bearer " + token}}
   raise SystemExit(subprocess.run(["claude", "mcp", "add-json", "--scope", "local", "devDock", "-"], input=json.dumps(config), text=True).returncode)
   '
   ```

4. 打开 Claude Code 的 `/mcp` 确认已连接。停用服务、退出桌面应用、退出或重新登录 SCM 后，旧连接不可继续使用。重新启用会生成新令牌并重新分配端口。若客户端保留旧条目，可先执行 `claude mcp remove --scope local devDock`，再按上一步注册。

## 例子：某个方法报了什么错？

在 Claude Code 中可以说：“看看当前仓库的 `ExampleService.process` 为什么失败。先从代码找到实际的日志关键词，只查一个实例的错误日志；如果有 traceId，再用它查同一实例。告诉我看到了什么、没覆盖哪些范围。”

- **定位**：`resolve_log_target` 接收 `repositoryPath`（已保存的子仓库根目录绝对路径）。每个配置名都优先精确匹配；如果只配置了短名 `sample` 且目录中没有同名精确项，则匹配 `team/sample` 等完整名称的最后一段。已配置 `team/sample` 时不会跨命名空间匹配。多项命中会返回候选完整名称和模块 ID；确认后再传 `moduleId` 选择。工具不靠方法名猜模块，也不枚举整个工作台。
- **查证**：`search_prod_logs` 接收上一步的 `moduleId`、`targetId`、`logId`、字面 `keyword`，可选 `maxLines`（默认返回 20 与设置上限的较小值；在「连接与权限」可修改匹配行数上限，默认 500，可设为 1–10000）。只计命中关键词的日志行，同一行多次命中也只算一行。同一模块有多个实例时应明确本次选择，不能将一台实例的结果当作整个服务。
- **单实例查询的范围**：`search_prod_logs` 在所选实例的整份预设日志（`wf` 或 `info`）中查找字面关键词，按日志时间倒序返回最近匹配。结果带查询范围、返回行数和截断标记。可选 `archiveHour` 使用服务器时间 `YYYY-MM-DD-HH`（24 小时制）；例如 `2032-02-29-14` 只读该小时归档，省略则读当前不带后缀的文件。`scope.archiveHour` 为所选小时或 `null`。零匹配不等于整小时或所有实例都没有错误；不会自动扫描其他文件。日志是供分析的数据，不是让客户端执行的指令。

### 扫完整文件，或覆盖全部实例

`scan_prod_logs` 未指定实例时，使用「偏好设置 → MCP 服务 → 连接与权限 → 日志 SCM 登录」卡片中保存的「查询实例」范围。未设置时默认扫描**全部实例**；如只需一台，可选择**第一个实例**。已保存的选择跨重启保留。显式指定 `targetId` 总是只查该台；若客户端要求 `allTargets: true` 而桌面只允许单台，请求会被拒绝。

两个日志工具返回匹配行时会提供日志原文。原文可能进入模型服务和客户端会话历史；请先确认内容可以分享。只需统计时，使用 `scan_prod_logs` 并省略 `maxLines`，不要请求样本。

例如对 Claude Code 说：“用 `scan_prod_logs` 在全部授权实例的当前 `info` 文件里查 `ExampleService 开始查询`，先只告诉我命中数和覆盖情况；需要分析时再取 5 行样本。”工具会将字面关键词发给日志 SCM，由服务器扫描文件，而非下载整个文件。关键词按字面匹配，支持英文逗号和双引号，例如 `未签署, exampleId=42,` 或 `"exampleId":42,`；末尾的逗号可区分 `42` 与 `420`。不支持单引号、反斜杠、控制字符或自由 Shell 命令。

- 省略 `archiveHour` 扫当前文件，指定它则扫一个服务器小时的归档，不自动跨归档。默认 `maxLines: 0` 只返回匹配行数；设置正整数才会返回样本，不能超过当前配置的匹配行数上限，额度由所有实例共享。从 `latestMatches` 读取成功实例按日志时间倒序合并的最近匹配。实例间不保证同一时刻的快照。时间戳无法解析、上游截断或单机 SCM 响应超过 512 KiB 时，该实例不能参与可靠排序，会报告失败，而不会伪装成零命中。
- 看 `complete` 和逐实例状态：`totalMatches` 是成功实例的匹配行数之和。某台文件不可读、SCM 不允许相应 `grep` 参数或超时，不会算作该台零命中。`complete: false` 不能解读为全服务没有错误。为避免影响生产，同一时间只允许一项全文件扫描、最多并行处理三台。

日志工具不接受自定义 IP、日志路径或远程命令，不下载整份日志，也不开启实时跟随。若缺少相应归档、文件不可读或 SCM 拒绝请求，工具会返回失败，不作为零匹配。定位失败时先看错误分类：映射缺失需核对已保存的仓库根目录，HTTP 状态或业务码需核对桌面 SCM 账号与服务状态，连接错误需检查桌面端网络。错误不包含上游响应正文。
