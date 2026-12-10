# 白狐标签

Windows 10 / 11 x64 桌面侧栏。界面使用 Rust 和 Slint，右侧保留为 Windows 应用工作区。

[下载 Windows x64 免安装版](https://github.com/mx-mixed/white-fox-note/releases/latest)

## 使用

- 解压 ZIP 并运行 `white-fox-note.exe`。侧栏底部可切换主页、记事本、任务和垃圾箱。主页显示未移入垃圾箱的标签，隐藏标签由眼睛按钮控制是否显示。
- 标签的灰蓝、橙、绿、红色条分别代表待处理、处理中、已完成、失败。任务报警时，记事本和垃圾箱页面上的主页、任务图标会红色闪烁。
- 点击标签打开详情。任务型标签可运行预设命令、查看输出和编辑状态。详情右上角可编辑、置顶或关闭，拖动标题栏会同时开启置顶。关闭详情时结束本次置顶。
- 解锁侧栏顶部的锁，双击标签并在第二次按下时拖动。也可以完成双击，再按住同一标签拖动。标签跟随鼠标，列表中的横线提示插入位置。拖到列表边缘可滚动，松手后保存顺序。右键可编辑、隐藏、今日隐藏或移到垃圾箱。今日隐藏在本地午夜结束，垃圾箱里的标签可右键还原。
- 「设置」里可以切换固定到左侧和自动隐藏。固定时 Windows 为左侧预留空间。自动隐藏时把鼠标移到左边缘即可唤出，侧栏顶部的图钉可保持展开。
- Windows 右下角托盘图标显示标签状态汇总。右键可打开指定标签、切换标签状态或退出程序。

### 记事标签

点击侧栏右上角的加号。新标签会出现在列表底部，右侧同时打开编辑页。填写名称会同步到侧栏。选择「任务」会打开配置文件，可在新标签的 `tasks` 数组中配置命令。

记事可分别使用 Markdown 和富文本。右上角的铅笔切换编辑和查看，进入编辑时光标会落在正文区。富文本工具栏支持加粗、斜体、删除线和项目符号。图片可通过工具栏选择或从剪贴板粘贴。选中富文本图片后，可用工具栏的减号和加号调整显示尺寸。原图独立保存。输入 crontab 表达式后，按 Enter 保存该标签的重置时间。

记事编辑和 Markdown 预览使用 Windows 原生 Rich Edit 控件。v0.1.6 保存的 Markdown、富文本和图片会沿用，编辑旧富文本时会保存原生格式。

## 配置

首次启动会在 `%LOCALAPPDATA%\WhiteFoxNote` 写入 `labels.json`。可以按 [示例配置](labels.example.json) 修改。

每条标签有唯一的 `id`、`title`、可选的 `description`、初始 `status` 和 `tasks`。状态值为 `pending`、`working`、`done` 或 `failed`。`type` 默认为 `task`，已有标签按任务型载入。`"type": "note"` 表示记事标签。

每个任务有标签内唯一的 `id`、`title` 和 `program`。通过 `args` 指定参数数组，通过 `cwd` 指定工作目录。相对的 `cwd` 从配置文件所在目录解析。比如 PowerShell 脚本可将 `program` 设为 `powershell.exe`，把 `"-NoProfile", "-File", "C:\\scripts\\build.ps1"` 放入 `args`。任务在点击后按当前 Windows 用户权限执行。

任务可以设置 `"update_status": true`，让标签在任务运行时显示「处理中」，并在任务完成后按启用状态更新的任务结果显示「已完成」或「失败」。该字段默认为 `false`，任务结果仍显示在详情里，标签状态可手动切换。

`complete_on` 决定任务何时结束，两种模式都能搭配 `update_status`。默认值 `"exit"` 等进程退出后按退出码判断成功或失败，并收集控制台输出。`"start"` 在进程成功启动后立即完成，详情显示启动结果，适合打开远程桌面或其他持续运行的程序。修改此字段会在下一次执行任务时生效。

### 定时重置标签

每个标签的重置计划独立设置，默认在 Windows 本地时间每天 `00:00` 重置为「待处理」。记事标签可在自己的编辑页填写「重置」。任务标签在 `labels.json` 的对应标签里填写 `reset_cron`，与 `tasks` 同级，保存后在设置中点「重新读取配置」。

| 配置 | 重置时间 |
| --- | --- |
| `"reset_cron": "0 0 * * *"` | 每天 00:00（默认） |
| `"reset_cron": "*/30 * * * *"` | 每小时的第 00、30 分钟 |
| `"reset_cron": "0 */2 * * *"` | 每两个小时的整点 |
| `"reset_cron": "0 9 * * MON-FRI"` | 周一到周五 09:00 |
| `"reset_cron": null` | 关闭这个标签的自动重置 |

表达式用五段 crontab 格式，依次为分钟、小时、日、月、星期。首次启用或修改计划时保留当前状态，从下一次计划时间开始重置。白狐关闭或电脑休眠期间错过一次或多次时，恢复运行后补重置一次。

重置会清除这个标签已记录的任务完成进度和已结束的运行结果。运行中的任务和插件继续运行，重置后收到的新完成结果或状态上报可计入新一轮。插件的控件和报警仍由插件管理。

### 按任务完成情况更新标签

打开「设置 → 编辑标签和任务」。在标签对象里，把 `complete_when` 放在和 `tasks` 同一级，保存后点「重新读取配置」。

所有任务都成功完成后，标签才自动变为「已完成」。

```json
"complete_when": { "mode": "all" }
```

只要求指定的任务时，填入同一标签内的任务 `id`。

```json
"complete_when": { "mode": "selected", "tasks": ["check", "build"] }
```

如果一个标签有五个任务，任意四个成功即可完成，填写所需的最少任务数。

```json
"complete_when": { "mode": "at_least", "count": 4 }
```

`count` 必须是 1 到当前标签任务总数之间的整数。同一任务重复成功仍只算一个。

启用此规则后，标签只在满足条件时自动更新，所需任务运行中或失败时保留标签原来的状态。可继续手动切换标签状态。规则按任务的 `complete_on` 或插件上报状态记入成功，任务本身的 `update_status` 无需设置。省略 `complete_when` 时沿用 `update_status`。

所需任务可以按任意顺序执行，成功记录保留到该标签下一次定时重置。重跑所需任务时会清除该任务上一轮的成功记录，改用新结果。修改任务命令、参数、工作目录、运行方式或完成时机后，需要用新配置重新完成该任务。已经标为「已完成」的标签可手动切回其他状态。

### 动态任务参数

在 `labels.json` 里添加与 `labels` 同级的 `variables`。示例配置提供 `today` 和 `yesterday`，使用本机日期，输出格式为 `yyyy-MM-dd`。把下面这项加到对应标签的 `tasks` 中，即可在运行脚本时传入昨天的日期。

```json
{
  "id": "daily-report",
  "title": "生成日报",
  "program": "powershell.exe",
  "args": ["-NoProfile", "-File", "C:\\scripts\\daily.ps1", "-Date", "{{yesterday}}"]
}
```

也可以在一个参数里拼接固定文字，例如 `--date={{today}}`。变量由 `program`、`args` 和可选的 `cwd` 定义。名称以英文字母或下划线开头，可包含英文字母、数字、下划线和连字符。每次点击运行，同一个变量只执行一次，取标准输出并去掉末尾换行。变量缺失、命令失败或没有输出时，任务详情会显示原因，主命令停在启动前。

示例中的「连接远程电脑」使用 `mstsc.exe` 和本机回环地址 `/v:localhost:53389`。使用时可以替换为自己的服务器地址。启用 `fit_work_area` 后，详情会显示主屏幕工作区的宽高。连接窗口在该工作区最大化，常驻侧栏和任务栏所占空间会自动扣除。远程桌面通过 Windows 凭据管理器使用为服务器保存的用户名和密码。

自动隐藏、状态、拖动顺序、隐藏和垃圾箱记录保存在同目录下的 `preferences.json`。记事正文和图片存放在 `notes` 目录。保留标签的 `id` 可在改名后沿用这些记录。启动参数 `--data-dir <路径>` 可指定配置目录。

### stdio 插件

在任务中加入 `"plugin": {}` 即可启用 JSON-RPC 2.0。插件启动后可在任务下方按行列显示或移除按钮与文字，也可更新任务状态、发起或解除报警。标签跟随、屏幕红色泛光和报警音在白狐的任务配置里设置。配置、消息格式和可运行示例见 [stdio 插件文档](docs/stdio-plugins.md)。

## DisplayWeave

侧栏使用 Windows AppBar 为普通最大化窗口预留工作区。内置的 [DisplayWeave 分区引擎](https://github.com/alexchaoss/DisplayWeave/blob/5290ade2e12b3e74db9789a24c6329c95a6b737b/docs/engine.md) 在独立后台进程中使用同一工作区，从外部调整支持的无边框全屏窗口。硬件独占全屏由游戏和显卡控制。上游授权见 [DisplayWeave-LICENSE.txt](engine/DisplayWeave-LICENSE.txt)。

独立版 DisplayWeave 正在运行时，白狐标签仍可通过 Windows 预留工作区，无边框全屏遵循独立版的配置。退出独立版后，白狐标签会在常驻模式下自动启用内置引擎。白狐标签切到自动隐藏时会释放 AppBar 和内置分区。

## 构建

需要 Windows x64、Rust 1.95、Git 和 Windows 自带的 .NET Framework 4.x 编译器。首次构建会获取固定修订的 DisplayWeave 源码，编译后的引擎会嵌入应用。

```powershell
cargo build --locked --release
Start-Process .\target\release\white-fox-note.exe
```

## 许可

白狐标签采用 [MIT 许可证](LICENSE)。DisplayWeave 和 Slint 各自适用其许可证。

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev/)
