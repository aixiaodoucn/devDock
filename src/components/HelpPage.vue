<script setup lang="ts">
import { computed, ref } from 'vue';
import { isWindows } from '../platform';
import {
  BookOpen,
  Boxes,
  CircleHelp,
  Search,
  ChevronDown,
  Package,
  Terminal,
  Layers,
  Palette,
  Archive,
  PanelLeft,
  Plug,
} from 'lucide-vue-next';

const tab = ref<'features' | 'guide' | 'faq'>('features');
const query = ref('');
const tabs = [
  { id: 'features', label: '功能概览', icon: Boxes },
  { id: 'guide', label: '使用说明', icon: BookOpen },
  { id: 'faq', label: '常见问题', icon: CircleHelp },
] as const;
const features = [
  {
    icon: Layers,
    title: '集中管理本地项目',
    text: 'uni-app 支持 App、Web、小程序，Node.js 支持 Web、小程序。微信、钉钉等统一归入小程序，具体目标由操作名称和命令区分。左侧列表可拖拽排序并保存；移除项目记录不会删除源码。',
  },
  {
    icon: Plug,
    title: '通过 MCP 查询生产日志和数据库',
    text: '让 AI 客户端通过 DevDock 查 SCM 日志或查询 SQLPad 只读数据库。先到「设置 → 连接与工具 → 工具目录」查看工具、参数和提问示例；浏览目录不需要登录，也不会执行查询。测试环境不走这两个生产通道。',
  },
  {
    icon: Package,
    title: 'APK 与 WGT 构建',
    text: '通过 HBuilderX 菜单生成资源，结合现有 Android 原生工程离线构建 APK；支持 Android、iOS WGT，分别配置 AppID。',
  },
  {
    icon: Terminal,
    title: '终端命令与 Node 版本',
    text: '读取 package.json 脚本，macOS 使用 Ghostty、Terminal、iTerm2、WezTerm、Kitty、Alacritty、Warp、Tabby 或 cmux，Windows 支持 Windows Terminal、PowerShell、WezTerm、Alacritty、Tabby 和 Warp。可跟随终端默认环境，或选择本地 nvm / nvm-windows / fnm 已安装版本。',
  },
  {
    icon: Terminal,
    title: '打开并执行命令',
    text: '在项目目录执行 claude、codex、git pull 等常用命令。设置可设全局默认，每个项目可单独选择专用命令；也可只打开目录，不执行命令。菜单栏提供相同快捷入口。',
  },
  {
    icon: Boxes,
    title: '小程序运行与发行',
    text: '配置 HBuilderX 运行、发行菜单。识别正在运行的项目，提示命令占用，并提供同项目运行任务的停止入口。',
  },
  {
    icon: PanelLeft,
    title: '菜单栏快捷操作',
    text: '从 macOS 菜单栏或 Windows 托盘搜索项目并执行命令，快速打开项目详情；关闭主窗口后可从托盘恢复，macOS 也可点击程序坞图标恢复。',
  },
  {
    icon: Archive,
    title: '配置备份与恢复',
    text: '导出完整 JSON 配置，导入时选择合并或替换。桌面备份包含项目、工具和连接设置。源码、构建产物和开发环境需另行迁移。',
  },
  {
    icon: Palette,
    title: '外观与工作区',
    text: '六种主题、可拖拽并记忆宽度的侧栏。项目目录下显示当前 Git 分支，分支信息只读；长项目名悬停可查看完整名称。',
  },
];
const guides = [
  {
    title: '首次使用',
    steps: [
      '进入「设置」，检测并确认 HBuilderX、终端和 JDK 路径。项目中填写的终端或 JDK 会优先于全局设置。',
      '点击左侧「添加项目」，选择项目类型和本地文件夹，再勾选需要使用的平台。',
      '按项目类型完成配置，保存后在项目详情中构建或执行命令。首次控制外部应用时，按系统提示授予权限。',
    ],
  },
  {
    title: '首次连接 MCP 客户端',
    steps: [
      '在桌面端打开「设置 → 连接与工具 → 连接与权限」。管理项目或批量操作后端 Git，使用「项目 SCM 登录」；查生产日志，使用「日志 SCM 登录」；查生产 SQLPad 时选择已授权的只读连接；使用数据库账号密码连接 MySQL，则添加 MySQL 直连。各连接相互独立。',
      '点击下方「本机 MCP 服务」的「启用」，保持 DevDock 运行。Claude Code 和 Codex CLI 可在「客户端注册」中直接注册；CodeBuddy / WorkBuddy 可复制通用 stdio 配置，合并到客户端的 MCP 设置，不要覆盖已有条目。',
      '在客户端新开会话或重连。例如在 Claude Code 输入 /mcp：正式版选 devDock，开发版选 devDock-dev。回到「工具目录」可直接复制提问示例。',
    ],
  },
  {
    title: 'MCP：管理 SCM 项目和后端 Git',
    steps: [
      '可创建 SCM 项目。修改时先读取项目选项和版本，再一次提交要改的字段、要添加或解除关联的模块。省略的内容保持不变；解除关联不会删除项目或 Git 仓库。',
      '例如：“把后端项目「订单服务」中 SCM 项目 123 涉及的仓库切换到开发分支，不推送。”必须指定 DevDock 中唯一的后端项目名称，再在主窗口分别确认预检和执行计划。',
    ],
  },
  {
    title: 'MCP：查询生产 SCM 日志',
    steps: [
      '从已保存模块映射的子仓库开始。resolve_log_target 用仓库根目录定位模块、实例和日志类型；同名模块有多个时，按完整名称选择，不要猜 ID。日志 SCM 与后端工作台的 SCM 独立登录。',
      'search_prod_logs 在单台实例的完整文件中查最近匹配；scan_prod_logs 可跨实例扫描。要最近 20 条，请指定 maxLines=20，结果按日志时间倒序合并。历史日志要给出服务器日期和小时，否则查的是当前文件。',
      '例如：“查当前仓库的生产 info 日志，扫描完整文件，统计‘请求超时’出现几次，并告诉我哪些实例没查完。”默认只计数；需要内容时可说“再取 3 行匹配样本”。',
      'scan_prod_logs 未指定实例时使用「日志 SCM 登录 → 查询实例」中保存的范围；未设置时扫描全部实例，也可改为只查第一个。返回的匹配行是日志原文，可能进入模型服务和客户端会话历史，请先确认可以分享。',
    ],
  },
  {
    title: 'MCP：直接读写 MySQL',
    steps: [
      '在「连接与权限 → MySQL 直连」填写数据库地址、端口和账号密码。测试连接后可搜索并勾选多个库，再保存并启用。勾选「在此设备记住密码」可在重启后继续使用，密码会明文保存在本机私有文件中，不使用钥匙串。',
      '默认严格校验 TLS；仅在服务器不支持 TLS 且网络环境适合时手动禁用。',
      '启用本机 MCP 服务后，AI 可按连接执行单条 SELECT、INSERT、UPDATE 或 DELETE。选了多个库时必须明确指定目标库。勾选列表不限制账号的跨库 SQL 权限。写入不逐次审批；断线或超时时先核对执行结果。',
    ],
  },
  {
    title: 'MCP：查询生产 SQLPad 数据库',
    steps: [
      '在 SQLPad 卡片勾选允许访问的 MySQL 或 PostgreSQL 连接，并从中选择一个默认库。保存变更前，请确认所有勾选连接在数据库端仅有只读权限。取消全部勾选并确认保存即可清空授权。',
      '用 prod_db_list_connections 查看已授权的连接和默认库。查看表结构或查询数据时可以指定已授权的连接 ID，省略时使用默认库。',
      '查看结构可以问：“查看 example_orders 的列名和类型，不读取业务行。”prod_db_describe_table 按顺序返回列名和类型，不再截取前 50 列；不在默认 schema 的表要同时说明 schema 名。',
      '查看数据可以问：“查询 example_orders 中状态为 pending 且金额大于 100 的记录，只返回订单号和状态，最多 5 行。”prod_db_query_readonly 单表明细查询需指定 1 至 10 个不重复的列名，省略 limit 时不自动限制行数，不接受自由 SQL。',
      '统计数据可以问：“按 example_orders 的 status 分组，统计每组订单数和 amount 总额。”groupBy 填分组列名，aggregates 的每项填写 fn 和输出别名 alias。可选 count、sum、avg、min、max，仅 count 可省略 column 来统计所有行。',
      'groupBy 和 aggregates 可分别使用，也可组合使用，传入的数组至少有一项。仅用 groupBy 可列出不同的分组键组合。分组键忽略大小写后不能重复，与聚合列合计最多 10 列。分组或聚合时可省略 columns，若填写则列名集合须与 groupBy 相同。',
      '可用 filter（column、value）做单列等值匹配，或用非空数组 filters 按 AND 组合条件，两者互斥。数组每项必填 column 和 value，可选 op（eq、ne、gt、gte、lt、lte），默认 eq。',
      '对已授权只读库查询表结构或数据，不会弹出 DevDock 逐次审批。客户端自己的工具权限仍然有效；查询结果会返回给发起请求的客户端。',
    ],
  },
  {
    title: '构建 Android APK / WGT',
    steps: [
      '在 uni-app 项目的「App 构建」配置中，确认 manifest 路径，分别填写 Android、iOS 的 uni-app AppID。',
      '构建 APK 还需配置已可独立构建的 Android 离线原生工程、模块、Gradle task 和兼容 JDK。旧工程优先使用其已验证的 JDK 版本。',
      '在项目详情选择构建目标，检查版本名称与版本号，点击「开始构建」。版本会写回源码，构建临时使用目标 AppID，结束后恢复原 AppID。',
      'WGT 保存在项目的 unpackage/release：Android 为「版本号.wgt」，iOS 为「版本号-ios.wgt」。APK 归档目录可配置，文件名保留 Gradle 原名。',
      '成功后可自动打开输出目录；点击日志下方的产物可在访达中定位。失败时先检查任务日志，取消后请同时确认 HBuilderX 内部操作的状态。',
    ],
  },
  {
    title: '运行 Node.js 项目',
    steps: [
      '在设置的「公共 Node.js 环境」统一选择终端默认、nvm 或 fnm，并检测或手动选择数据目录。只有一个 Node 可直接使用终端默认；添加项目时只选择精确版本或跟随默认。未设置公共模式时，旧项目继续保留原配置。',
      '读取 package.json 脚本，选择添加为命令，也可以手动填写。按需为项目选择专用终端。',
      '在命令列表点击「执行」，终端会进入项目目录；若指定 Node 版本，macOS 的 nvm 加载脚本启用，fnm 按已安装目录前置本会话 PATH；Windows 两种管理器均只前置所选 node.exe 所在目录。确认版本可用后再执行命令，不改变全局默认，不自动安装或改用其他版本。每条终端命令可在「运行与发行」中单独填写环境变量，如 KEY=VALUE;KEY2=VALUE2。JSON 等复杂值可用单/双引号包裹，引号内分号不会被拆分；执行该命令前导出，仅作用于本次终端。',
      '运行日志和服务停止在对应终端中处理。DevDock 的「已触发」表示命令已交给终端，不代表服务已启动成功。',
    ],
  },
  {
    title: '运行与停止小程序',
    steps: [
      '自定义菜单使用「读取 package.json uni-app.scripts」，从正在配置的项目目录读取脚本并添加运行或发行操作。每个脚本的 title 作为完整菜单名称，不按 dev/prod 名称猜用途。',
      '内置公共菜单可使用「读取 HBuilderX 菜单」。注意：读取的是 HBuilderX 当前激活项目的菜单，不一定是正在配置的项目；目标项目的自定义脚本请从 package.json 读取。',
      '两种读取结果分别展示，切换项目目录后会清除旧候选。读取文件不需要辅助功能权限或切换窗口；HBuilderX 菜单读取需要权限，但不主动切换项目。实际执行时才定位并校验目标项目。',
      '同名命令被其他项目占用时，提示实际运行项目，当前项目不会启动。停止按钮会使用原菜单名称前加「停止」的对应菜单。',
      '停止前必须能确认运行者属于当前项目；跨项目或无法确认归属时拒绝停止。自定义发行会在菜单后弹出「微信小程序发行」等确认页，DevDock 识别到发行弹框后会点击其中的发行按钮；无法识别按钮时按回车确认默认发行按钮，未检测到发行弹框则不会盲按。菜单触发后的编译、预览和发行结果请在 HBuilderX 查看。',
    ],
  },
  {
    title: '打开项目目录并执行命令',
    steps: [
      '进入「设置 → 终端命令」，添加名称和执行内容，例如 Claude Code 对应 claude、拉取代码对应 git pull。快捷添加仅提供示例，不会安装工具或执行命令。',
      '在本模块选择默认终端和路径，勾选需要使用的命令。点击命令右侧「设为默认」后保存，未单独设置的项目会共用它；再次点击「默认命令」可取消，不设默认时不自动执行命令。',
      '在项目详情选择专用命令会立即保存，仅影响当前项目；选择「默认」可取消覆盖。点击「打开并执行」先进入目录再执行所选命令，未选择可用命令时提示配置。「仅打开目录」始终不执行命令。',
      '菜单栏快捷弹框中，项目折叠箭头右侧的终端图标仅打开目录，播放图标进入目录并执行项目专用或全局默认命令。未配置可用命令时只进入目录；已禁用或删除的项目专用命令不会被其他命令替代。',
      '终端使用项目配置，未指定时使用全局终端。命令使用终端默认环境，不强制启用项目为 npm 选择的 Node 版本。交接后的结果、日志和退出在终端查看。命令配置、全局默认和项目选择均随 JSON 备份保存。',
    ],
  },
  {
    title: '后端项目组与 SCM 分支',
    steps: [
      '选择后端类型并设置父目录，扫描自动过滤以点开头的文件夹；勾选后点击「保存项目」即添加。名称与目录同行显示，编辑弹框无需填写 SCM 信息，已有映射会保留；remote 和 SCM 分支在工作台只读展示。普通目录默认不选，已有配置不会因重复扫描被覆盖。',
      '在「设置 → 连接与工具 → 连接与权限 → 项目 SCM 登录」输入 SCM HTTPS 根地址和账号密码登录，可勾选「在此设备记住密码」，密码会明文保存在本机私有文件中；重启或会话过期时可自动登录一次。项目列表按当前登录账号与全部状态加载，包含待处理项目；下拉默认最多展示 6 条，更多项目滚动查看，支持按 ID/名称搜索，选中后自动收起。只填开发 SCM 项目 ID 后加载模块，会自动匹配并保存本地开发分支；测试项目可选，填写后自动填入同仓库编号的测试分支，未填写测试 SCM 项目 ID 时不请求测试模块，清空旧测试目标且不显示旧测试分支，禁用「checkout(test)」和「merge(dev->test)」。分支直接以文字展示，无需修改或单独保存；同步失败可重新加载模块重试。「SCM 项目与仓库」统一展示当前开发 SCM 模块和本地目录，每个关联仓库集中显示开发、测试和本地当前分支；未关联模块提供添加本地目录入口，不可勾选操作。测试独有模块不展示，其他本地配置仍可在编辑项目中维护；密码和 Cookie 不进入项目配置或备份。',
      '有效 SCM 会话会在进程内复用，同一 Cookie 不随每次进入页面或加载项目反复写入本机私有存储。保存失败时会提示，当前会话仍可在内存中使用。',
      '切换按钮需要当前开发来源已加载并保存、至少勾选一个关联仓库、开发分支和远端已填、Git 工作区正常且干净，并且没有加载/保存或执行任务；不满足时页面会说明具体原因。点击按钮先生成预检计划，确认后才切换；测试项目未填写不影响开发分支切换。「checkout(test)」还要求已填写测试 SCM 项目 ID、已加载当前测试来源且有明确测试分支；切换后重新获取远端，并仅快进同步最新测试分支，不合并开发代码、不推送，不要求当前在开发分支。「checkout(master)」固定使用本地 master 或所选 remote 的 master 跟踪分支；不存在时提示，不改切 main；切换后同样仅快进同步，不推送。本地领先保留提交，分叉停止；无远端的本地仓库只切换。有未暂存、已暂存或未跟踪改动时禁止操作，预检与执行前都会重新检查，网络等待后还会再次核验。',
      '合并以配置的开发分支为来源，无需先切换分支，原目录保持当前分支。预检和执行开始时均会获取远端的开发分支和测试分支；预检不修改本地代码，执行时任一远端分支偏离已确认的提交都需重新预检。本地开发分支落后于远端时：若原目录当前就在开发分支上，应用会先快进同步本地开发分支；若当前在其他分支，则直接使用预检确认的远端开发分支提交，不更新本地开发分支。本地没有开发分支时使用远端提交，不创建本地分支；远端没有同名开发分支时使用本地已提交代码，本地领先的提交会保留。',
      '应用在测试分支的工作树中快进同步测试分支并执行合并。如果测试分支已在可复用的工作树中检出，预检会显示路径，确认计划即同意复用；合并成功或中止后均保留该工作树，失败时仍可按原处理卡指引处理。没有已检出的工作树时，应用会创建临时工作树。原目录若检出开发分支，须干净且不在合并或变基中；若既不在开发分支也不是目标工作树，原目录的工作内容不会被改动。目标工作树须干净且可用。遇到分叉、分支缺失或合并冲突时会停止，成功结果不会被强制回滚。',
      '勾选仓库，点击「pull(current)」并核对每个仓库的本地分支和目标远程分支，然后确认执行。已有上游时使用所配置远端上的上游分支；未设置上游时使用该远端的同名分支。只允许快进，本地领先时保留提交，不切换分支、不推送；分叉或预检后远端变化时停止。',
      '勾选仓库后可点击「push(current)」，要求各仓库均已检出本地分支、工作区干净且远端有效。预检后确认各仓库当前分支和远端同名目标才推送已确认提交；不切分支、不合并、不强制推送，远端领先或分叉时暂停，不受测试分支推送和 pom.xml 合并选项影响。',
      '合并暂停时，按文件和工作树行号显示 pom.xml 冲突块。可识别的版本变更会标注所属 Maven 依赖、插件、父 POM 或属性。可逐处选择测试或开发分支的内容，选齐后统一应用。仍有其他冲突时，请打开保留的工作树手工处理。',
      '冲突可打开保留的工作树手工处理，或显式中止；中止开发代码合并会保留已完成的开发分支与测试分支快进同步。解决所有冲突并暂存后，勾选确认并点击「已手工解决，完成处理」，应用会完成合并提交；如果已手工完成合并提交，请确认工作树干净后进行相同操作。原批次会继续处理后续仓库，当前仓库需自行推送。进入工作台会自动显示实际执行过的待处理操作，以仓库名称和中文状态区分；执行结果显示成功、失败和未执行数量及原因。未确认执行的预检记录不再显示为历史操作，恢复后不会自动继续。「合并成功后推送测试分支」默认勾选。确认计划且合并成功后执行普通推送，只需本地合并时可在预检前取消勾选。',
    ],
  },
  {
    title: '项目环境体检',
    steps: [
      '在项目详情点击「环境体检」，查看目录、终端、Node、环境变量语法及当前项目所需构建配置的检查结果。异常项优先处理，警告项按说明确认；不适用项不会阻止其他平台使用。',
      '体检不启动开发工具、不执行命令或修改源码。只有主动点击「请求授权」才弹出系统提示，开启权限后点击「重新体检」。可通过「编辑项目」或「设置」修正配置，再重新检查。',
      '路径或安装文件存在不代表工具链完全兼容。终端默认 Node、JDK/Gradle 兼容性及实际目录写权限仍需按提示确认；Windows 暂不支持的 HBuilderX/App 构建项会标为不适用。',
    ],
  },
  {
    title: '查看构建历史',
    steps: [
      '在 uni-app 的「构建配置」标题右侧点击「构建历史」，进入当前项目的独立历史页。可查看版本、分支、耗时与成功、失败、取消或中断状态，重启后仍保留；点击「返回构建配置」可返回原先的构建目标。',
      '通过「最多显示」选择 10、20、50、100、200、500 或 1000 条记录，默认 20 条，本机会记住选择。页面展示数量不影响历史存储，减少展示条数不会删除记录或产物。',
      '点击「保留设置」可配置每项目保留 1～1000 条已结束记录，默认 100 条，对所有项目生效。降低上限需再次确认，保存后立即清理各项目最旧的超限条目，并显示清理数量；实际产物及运行中记录会保留。',
      '展开记录查看结果摘要与产物。文件存在时可在文件管理器中定位，已移动或删除的产物会标记缺失；运行中记录不能移除，确认移除其他记录只删历史条目，不删实际文件。',
      '仅记录本应用管理的 APK/WGT 构建，不将终端或菜单的「已触发」当作构建成功。历史不保存环境变量、命令或完整业务日志，当前日志仍在「任务输出」中查看。',
    ],
  },
  {
    title: '备份与迁移配置',
    steps: [
      '进入「设置」导出 JSON，保存项目和全局工具设置。桌面版还会导出 MySQL 直连、Jump、SCM 和 SQLPad 的连接设置。连接密码和登录会话不会导出。命令里填写的敏感值也会包含在备份中，请妥善保管。',
      '导入时，「合并」更新匹配项目并追加新项目，保留本机工具设置，连接冲突时保留本机设置。「替换」覆盖项目、工具和备份中包含的连接设置。本机已有登录会话或已保存凭据的 SCM 和 SQLPad 账号会保留。旧备份缺少连接设置时，两种模式都保留本机连接。',
      '迁移到其他机器后检查目录、终端、JDK 和 Node 管理器/版本；旧 nvm 选择会保留，fnm 选择也不会被自动替换。重新检测并选择本机安装，或明确改为终端默认环境，再执行命令。',
    ],
  },
];
const faqs = [
  {
    question: 'MCP 显示已注册，为什么客户端仍提示 Connection closed 或 ECONNREFUSED？',
    answer:
      '已注册只表示客户端保存了启动配置。先确认对应版本的 DevDock 正在运行，且「本机 MCP 服务」已启用，再在客户端重连。若使用手动 HTTP 连接，重新启用后要更新地址和令牌；stdio 注册通常无需重配。不要把令牌发给 AI 或提交到仓库。',
  },
  {
    question: 'MCP 日志查到 0 条，是否说明线上没有打印？',
    answer:
      '不一定。先确认 info / wf 文件、服务器小时和实例范围。两个工具都扫描所选的完整文件，不自动查询其他小时的归档。若 complete 为 false，表示有实例未完成，超时或失败不是零命中。',
  },
  {
    question: 'MCP 扫描日志有匹配，为什么没有正文？',
    answer:
      'scan_prod_logs 默认只统计匹配行数，不返回正文。需要查看原文时，可以要求“取最近 3 行匹配样本”，即设置 maxLines=3。',
  },
  {
    question: 'SQLPad 会话过期，或 MCP 数据库查询超时，该怎么办？',
    answer:
      '若勾选了「在此设备记住密码」，会话过期后会尝试自动登录一次；失败时在「连接与权限」重新登录。不必重新注册 MCP，请核对只读连接授权。若提示请求已发出但执行状态未知，应先核对 SQLPad 的查询记录，不要自动重试。',
  },
  {
    question: '支持哪些系统？后端项目可以运行吗？',
    answer:
      'macOS 支持现有构建与菜单自动化；Windows 基础版提供项目管理、终端执行、环境变量、Node 选择、Git 和备份，真实 Windows 行为需在实机验收。HBuilderX 自动化与 APK/WGT 构建暂未支持 Windows。后端项目支持父目录与子仓库管理、SCM 登录及分支映射、批量切换开发或测试分支、合并到测试分支，不启动后端业务服务。',
  },
  {
    question: '如何检查并安装 DevDock 新版本？',
    answer:
      '安装版启动时检查一次 GitHub 最新正式 Release，之后每 4 小时检查，也可点击右上角版本号手动检查。发现新版本后点击旁边的「更新」下载；下载并通过签名校验后才显示「重启更新」，保存配置后点击即可安装并重启。任务执行中需先等待完成；下载、待重启和安装期间暂停定时检查。失败可重试，退出应用会清除本次内存中的下载。浏览器预览与开发模式不执行真实更新；首次带更新功能的版本需手动安装，草稿和预发布版本不会自动提示。',
  },
  {
    question: 'iOS 可以直接生成安装包吗？',
    answer:
      '目前 iOS 仅支持生成 WGT 热更新包，不生成 IPA。Android 支持 APK 与 WGT。WGT 需要配合已有且兼容的 App 基座使用。',
  },
  {
    question: '提示辅助功能权限不足，该怎么处理？',
    answer:
      '执行需要辅助功能的操作时，DevDock 会请求 macOS 原生授权提示，并尝试打开「系统设置 → 隐私与安全性 → 辅助功能」。手动允许 DevDock 后，返回应用重新执行即可，每次重试都会重新检测权限，不要求先重启。系统是否自动将应用列入列表由 macOS 决定，未列出时仍可点击「＋」添加当前运行的 DevDock。若授权后重试仍失败，请确认已授权的应用路径与当前运行版本一致，必要时再退出重开。macOS 对 System Events、HBuilderX 或终端的自动化控制也可能单独弹出授权提示；若设置未自动打开，可手动进入上述位置。',
  },
  {
    question: '执行 npm run dev 也需要辅助功能权限吗？',
    answer:
      'npm 本身不需要。DevDock 支持的 macOS 终端均通过原生 AppleScript 或命令行启动，不需要辅助功能权限。Terminal、Ghostty、iTerm2 首次可能需要允许自动化控制；WezTerm、Kitty、Alacritty 通过原生命令行创建新窗口；Warp 使用启动配置，Tabby 需确认 Run，cmux 需先启动并允许外部控制。项目终端配置会覆盖全局设置。HBuilderX 构建和菜单操作仍需要辅助功能权限。Windows 终端不涉及 macOS 辅助功能权限。',
  },
  {
    question: '为什么脚本读取、HBuilderX 菜单读取或执行失败？',
    answer:
      '读取 uni-app.scripts 时，检查正在配置的项目目录中是否有合法的 package.json，脚本是否包含 title 和 env.UNI_PLATFORM。H5/Web 脚本归入 Web，微信、支付宝、钉钉、百度、抖音等 mp-* 脚本归入小程序；其他不支持的平台会注明不能导入。读取 HBuilderX 菜单需确认应用已启动及辅助功能权限，结果来自 HBuilderX 当前激活项目，不一定是正在配置的项目。实际执行时还需能识别目标项目的 App.vue 和窗口上下文，不同 HBuilderX 版本可能需要适配。',
  },
  {
    question: '为什么提示其他项目已经在运行，或不允许停止？',
    answer:
      'HBuilderX 的同名命令可能共用运行槽位。DevDock 会读取实时编译进程判断实际项目，避免将当前编辑的项目误认成运行者。跨项目占用时不会替你停止；无法可靠确认归属时也会拒绝停止，请到 HBuilderX 中确认。',
  },
  {
    question: '“已触发”是不是代表构建或启动成功？',
    answer:
      '终端和 HBuilderX 菜单操作的「已触发」只表示命令交接或菜单触发完成，实际结果需要在对应工具中查看。DevDock 管理的 APK/WGT 构建会另外检查产物，再报告成功或失败。',
  },
  {
    question: 'Node 版本列表为空，或指定版本无法启用怎么办？',
    answer:
      '先在设置选择公共 nvm 或 fnm，并检测或手工填写 NVM_DIR / NVM_HOME 或 FNM_DIR 数据根目录；检测到多个目录需主动选择。再到项目中获取对应已安装版本。这里不会下载版本、运行管理器或改变其全局默认。缺失的已保存版本会保留并提示；公共模式未设置的继承项目会阻止执行并提示配置，旧项目继续按原环境兼容。指定版本启用失败时不会继续运行原命令。',
  },
  {
    question: '点击执行后终端没有正确运行命令怎么办？',
    answer:
      '检查项目目录与终端路径。Ghostty 需要支持 AppleScript 的新版，确认 macos-applescript 未设为 false；Terminal、Ghostty、iTerm2 需要允许 DevDock 自动化控制。WezTerm、Kitty、Alacritty 使用原生参数创建新窗口，请在终端中检查命令执行结果和 shell 配置。Warp 需支持 Launch Configurations；Tabby 请确认已点击 Run；cmux 请先启动并允许外部控制，失败时不会自动重试。Windows 支持 Windows Terminal、PowerShell、WezTerm、Alacritty、Tabby、Warp；Tabby 需确认 Run，Warp 需已注册 warp:// 协议。命令使用 PowerShell 语法；npm.ps1 被策略限制时可使用 npm.cmd run dev，不修改组织执行策略。',
  },
  {
    question: 'APK 构建报 JDK 或 Gradle 错误怎么办？',
    answer:
      '先查看日志里的实际 JDK 版本与路径，确认它和原生工程的 Gradle、Android Gradle Plugin 兼容。旧工程常需要 JDK 8；项目 JDK 优先于全局设置。兼容参数不能替代工具链匹配，还需确认 SDK、签名和离线原生工程自身能够正常构建。',
  },
  {
    question: '版本和 AppID 会修改我的源码吗？',
    answer:
      '你填写的新版本会写回源码；APK 还会同步原生模块版本，可选同步 main.js。AppID 只在构建时临时切换，成功、失败或取消后恢复。若恢复前 AppID 被另外修改，应用保留冲突记录，不强行覆盖。异常退出后下次启动会尝试恢复，请关注恢复提示。',
  },
  {
    question: '取消任务会停止所有外部操作吗？',
    answer:
      '取消可以停止 DevDock 管理的构建子进程并恢复 AppID，但无法保证撤回 HBuilderX 已开始的内部操作或终端已收到的命令。终端服务请在终端停止，HBuilderX 内部任务请在 HBuilderX 中确认。',
  },
  {
    question: '关闭窗口后如何再次打开？如何退出应用？',
    answer:
      '关闭主窗口会将其隐藏，应用保留在菜单栏。点击程序坞图标，或点击菜单栏图标后选择「打开 DevDock」，都可恢复主窗口。右键菜单栏图标选择「退出 DevDock」才会退出；退出前会等待受管理任务取消和 AppID 恢复。',
  },
  {
    question: '为什么看不到 Git 分支？可以切换分支吗？',
    answer:
      '分支信息显示在项目目录下方，进入项目或窗口重新获得焦点时刷新。非仓库显示「非 Git 仓库」，detached HEAD 显示「游离 HEAD」。读取失败可悬停查看原因，检查 Git 是否安装和目录是否可访问。此功能只读，不提供分支切换。',
  },
  {
    question: '浏览器预览为什么不能构建或执行命令？',
    answer:
      '浏览器预览仅用于查看界面，使用独立的预览数据，不读取桌面项目配置，也不能控制本地工具。构建、文件选择、终端和菜单自动化需要在 DevDock 桌面应用中使用。',
  },
];
const filteredFaqs = computed(() => {
  const needle = query.value.trim().toLowerCase();
  return faqs.filter((faq) => `${faq.question} ${faq.answer}`.toLowerCase().includes(needle));
});
</script>

<template>
  <section class="help-page">
    <div class="page-heading">
      <div>
        <div class="eyebrow">DEVDock / HELP</div>
        <h1>使用帮助<span class="heading-dot">.</span></h1>
        <p class="help-intro">了解能做什么，找到使用方法和常见问题的答案。</p>
      </div>
      <BookOpen class="help-heading-icon" :size="32" aria-hidden="true" />
    </div>
    <nav class="tabs help-tabs" aria-label="帮助分类">
      <button
        v-for="item in tabs"
        :key="item.id"
        :class="{ active: tab === item.id }"
        :aria-current="tab === item.id ? 'page' : undefined"
        @click="tab = item.id"
      >
        <component :is="item.icon" :size="15" />{{ item.label }}
      </button>
    </nav>
    <div v-if="tab === 'features'">
      <div class="help-scope">
        <span class="local-dot"></span
        >{{
          isWindows
            ? 'Windows 基础版 · HBuilderX / App 构建暂不支持'
            : 'macOS · 后端业务运行待支持 · iOS 仅支持 WGT'
        }}
      </div>
      <div class="help-features">
        <article v-for="feature in features" :key="feature.title" class="panel help-feature">
          <component :is="feature.icon" :size="19" class="help-feature-icon" aria-hidden="true" />
          <h2>{{ feature.title }}</h2>
          <p>{{ feature.text }}</p>
        </article>
      </div>
    </div>
    <div v-else-if="tab === 'guide'" class="help-guides">
      <article v-for="(guide, index) in guides" :key="guide.title" class="panel help-guide">
        <h2>
          <span class="help-step-number">0{{ index + 1 }}</span
          >{{ guide.title }}
        </h2>
        <ol>
          <li v-for="step in guide.steps" :key="step">{{ step }}</li>
        </ol>
      </article>
    </div>
    <div v-else class="help-faqs">
      <label class="help-search"
        ><Search :size="16" /><input
          v-model="query"
          type="search"
          aria-label="搜索常见问题"
          placeholder="搜索问题，例如 MCP、SQLPad、权限、Node…"
      /></label>
      <p class="help-result-count">{{ filteredFaqs.length }} 个问题</p>
      <details v-for="faq in filteredFaqs" :key="faq.question" class="help-faq">
        <summary>{{ faq.question }}<ChevronDown :size="15" /></summary>
        <p>{{ faq.answer }}</p>
      </details>
      <p v-if="!filteredFaqs.length" class="panel help-no-results">
        没有匹配的问题，试试其他关键词。
      </p>
    </div>
  </section>
</template>

<style scoped>
.help-page {
  max-width: 1100px;
  margin: auto;
  padding: 20px 24px 28px;
}
.help-intro {
  color: var(--text-secondary);
  font-size: 12px;
  margin-top: 8px;
  line-height: 1.6;
}
.help-heading-icon,
.help-feature-icon {
  color: var(--accent-text);
  flex-shrink: 0;
}
.help-tabs {
  margin-bottom: 18px;
}
.help-scope {
  display: flex;
  align-items: center;
  gap: 7px;
  margin-bottom: 14px;
  color: var(--text-secondary);
  font-size: 11px;
  line-height: 1.7;
}
.help-features {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 12px;
}
.help-feature {
  padding: 18px;
}
.help-page h2 {
  font-size: 14px;
  line-height: 1.5;
}
.help-feature h2 {
  margin: 10px 0 7px;
}
.help-feature p,
.help-faq p,
.help-guide li {
  color: var(--text-secondary);
  font-size: 12px;
  line-height: 1.9;
  overflow-wrap: anywhere;
}
.help-guides {
  display: grid;
  gap: 12px;
}
.help-guide {
  padding: 18px 20px;
}
.help-guide h2 {
  display: flex;
  align-items: center;
  gap: 10px;
}
.help-step-number {
  color: var(--accent-text);
  font-family: var(--mono);
  font-size: 11px;
}
.help-guide ol {
  margin: 12px 0 0;
  padding-left: 22px;
}
.help-guide li + li {
  margin-top: 7px;
}
.help-search {
  display: flex;
  flex-direction: row;
  align-items: center;
  gap: 8px;
  color: var(--muted);
  border: 1px solid var(--line);
  background: var(--surface);
  border-radius: 7px;
  padding: 0 12px;
}
.help-search > svg {
  flex-shrink: 0;
}
.help-search input {
  flex: 1;
  min-width: 0;
  padding: 10px 0;
  border: 0;
  background: none;
  box-shadow: none;
}
.help-result-count {
  color: var(--muted);
  font-size: 11px;
  margin: 12px 0;
}
.help-faq {
  border-bottom: 1px solid var(--line);
}
.help-faq summary {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 12px;
  padding: 15px 0;
  font-size: 13px;
  font-weight: 500;
  cursor: pointer;
  list-style: none;
}
.help-faq summary::-webkit-details-marker {
  display: none;
}
.help-faq summary svg {
  flex-shrink: 0;
  color: var(--muted);
}
.help-faq[open] summary {
  color: var(--accent-text);
}
.help-faq[open] summary svg {
  transform: rotate(180deg);
}
.help-faq p {
  padding: 0 24px 16px 0;
}
.help-no-results {
  color: var(--muted);
  font-size: 12px;
  padding: 24px;
  text-align: center;
}
@media (max-width: 900px) {
  .help-page {
    padding: 20px 20px 24px;
  }
  .help-features {
    grid-template-columns: 1fr;
  }
}
</style>
