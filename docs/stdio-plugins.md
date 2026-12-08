# stdio 插件

白狐标签启动插件后，通过子进程的标准输入和标准输出交换 JSON-RPC 2.0 消息。每次点击运行会创建一条连接，绑定到当时的标签和任务。外部程序决定何时显示或移除控件、更新状态、报警和解除报警。它可以自行连接 HTTP、SSE 或其他服务。

## 配置任务

在白狐标签中打开「设置 → 编辑标签和任务」，把下面的对象加进对应标签的 `tasks`。保存后选择「重新读取配置」，再点击任务启动插件。将 `alarm-plugin.ps1` 放到 `labels.json` 同目录，或在 `args` 中填入脚本的完整路径。

```json
{
  "id": "watch-job",
  "title": "监控任务",
  "program": "powershell.exe",
  "args": ["-NoProfile", "-NonInteractive", "-File", "alarm-plugin.ps1"],
  "update_status": true,
  "plugin": {
    "alarm": {
      "follow_label": true,
      "screen_glow": true,
      "sound": true,
      "sound_duration_ms": 3500
    }
  }
}
```

| 配置 | 默认值 | 作用 |
| --- | --- | --- |
| `plugin` | 省略 | 加入 `{}` 即可启用 stdio 插件模式 |
| `alarm.follow_label` | `true` | 当前任务报警时，所在标签也红色闪烁 |
| `alarm.screen_glow` | `false` | 在所有显示器边缘显示红色泛光，鼠标可穿透 |
| `alarm.sound` | `false` | 报警时播放声音 |
| `alarm.sound_duration_ms` | `3000` | 声音持续的毫秒数，`0` 表示静音。解除报警时会提前停止 |
| `update_status` | `false` | 允许任务状态同步到当前标签。标签报警效果由 `follow_label` 控制 |

当前标签里只要还有启用了 `follow_label` 的任务报警，标签就继续闪烁。多个报警的泛光或声音各自按配置计算，至少有一个需要时就继续显示或播放。

插件也支持 `cwd`、动态参数和 `complete_on`。默认 `complete_on: "exit"`，启动时进入「处理中」，正常退出后无主动上报状态则记为「已完成」。设为 `"start"` 时，进程启动成功即记为「已完成」，同时保持 stdio 连接。之后插件仍可上报状态。非零退出码会显示为失败，进程退出、任务移除或白狐退出会解除该连接的报警。修改执行命令会关闭旧连接，修改报警选项会应用到已有报警。`update_status` 启用时，只要标签下还有跟踪状态且处于处理中的任务，标签就显示「处理中」。

配置标签级 `complete_when` 时，插件任务可以与普通任务一起参与完成条件。插件处于 `done` 时记入成功，任务的 `update_status` 由标签级规则接管。详见 [按任务完成情况更新标签](../README.md#按任务完成情况更新标签)。

标签定时重置会开始新的完成周期。正在运行的插件会保持连接和界面。若插件仍监控新周期的业务，可重新上报 `task.state`，包括再次发送相同的状态。重置前已经确认的启动成功或显式状态不会在连接正常关闭时重复计入。

## 消息格式

- 使用 UTF-8 无 BOM。每条 JSON 消息占一行，接受 LF 或 CRLF。写完立即 flush。插件 → 白狐的单行 JSON 上限为 64 KiB。
- 插件从 `stdin` 读协议消息，向 `stdout` 写协议消息。运行日志请写到自己的文件，白狐不采集插件的 `stderr`。
- 插件可发送带 `id` 的请求或省略 `id` 的通知，支持 JSON-RPC 批量消息。请求成功返回 `result: null`，通知没有回包。白狐向插件发送的 `controls.action` 和 `alarm.action` 也是通知。
- 作用范围由白狐绑定到子进程连接。方法参数无需传 `label_id` 或 `task_id`，带额外字段的参数会被拒绝。各连接可独立使用相同的控件和报警 ID。这个限制适用于白狐协议，脚本进程仍以当前 Windows 用户权限运行。
- stdio 本身无需监听端口。若插件还要接收别的程序发来的 HTTP 或 SSE 数据，由插件自行负责。

### `task.state`

更新当前任务。`state` 可选 `pending`、`working`、`done`、`failed`。状态文字与报警效果独立。

```json
{"jsonrpc":"2.0","id":1,"method":"task.state","params":{"state":"working"}}
```

```json
{"jsonrpc":"2.0","id":1,"result":null}
```

### `controls.set`

在当前任务下方显示按钮或文字。插件可在启动后立即发送，然后随外部状态更新。普通控件与报警独立，进程退出或连接关闭时清除。

```json
{"jsonrpc":"2.0","id":2,"method":"controls.set","params":{"items":[{"id":"status","type":"label","row":1,"column":1,"text":"等待确认","hover":"数据已拉取，点击确认后继续处理。"},{"id":"confirm","type":"button","row":1,"column":2,"text":"确认","action":{"type":"message","message":{"operation":"confirm"}}}]}}
```

- `row` 从 1 到 12，`column` 从 1 到 6。未占用的格子保留空位，排不下的列可横向滚动。
- `id` 在该任务连接内唯一，最多 128 字节。`text` 最多 80 个字符。文字控件可通过 `hover` 提供最多 600 个字符的详情，鼠标悬停时显示。
- `button` 需要 `action`，支持回传消息、HTTP 请求和显示图片。动作参数和下文报警按钮一致。`label` 支持可选的 `hover`，不执行动作。
- 消息只更新列出的控件。复用同一 `id` 可换文案、动作或位置。一个格子只允许一个控件。如果需要交换两个控件的位置，可在同一条请求里更新它们。发生冲突时整条请求被拒绝，带 `id` 的请求收到 `-32602`。

### `controls.remove`

按 ID 移除当前任务的控件。可一次移除多个控件，未知 ID 可以直接忽略。

```json
{"jsonrpc":"2.0","method":"controls.remove","params":{"ids":["confirm"]}}
```

### `controls.action`

点击普通控件的 `message` 按钮时，白狐向原插件进程发送通知，原样携带该按钮配置的值。

```json
{"jsonrpc":"2.0","method":"controls.action","params":{"id":"confirm","message":{"operation":"confirm"}}}
```

### `alarm.raise`

让当前任务红色闪烁，并在任务下方显示一行按钮。下面是一条完整消息，实际发送时保持在同一行。

```json
{"jsonrpc":"2.0","method":"alarm.raise","params":{"alarm_id":"job-42","buttons":[{"id":"resume","label":"继续","action":{"type":"message","message":{"operation":"resume","job_id":42}}},{"id":"stop","label":"停止","action":{"type":"http","mode":"direct","method":"POST","url":"https://example.com/jobs/42/stop","body":{"reason":"manual"}}},{"id":"details","label":"打开详情","action":{"type":"http","mode":"browser","url":"https://example.com/jobs/42"}},{"id":"preview","label":"查看截图","action":{"type":"image","path":"job-42.png"}}]}}
```

每条连接同时显示一条报警。重复发送相同的 `alarm_id` 会更新按钮，声音时长从第一次报警算起。发送新 ID 会替换当前报警并重新计时。可省略 `buttons` 或传 `[]`。每条报警最多 12 个按钮，按钮 `id` 在同条报警内唯一，`label` 上限 40 个字符。报警和按钮 ID 均为非空字符串，上限 128 字节。

| `action.type` | 参数 | 点击效果 |
| --- | --- | --- |
| `message` | `message`（任意 JSON 值） | 向该插件发送 `alarm.action`，原样携带配置的值 |
| `http` | `url`、`mode`、`method`、可选 `body` | `direct` 由白狐发起请求，超时为 15 秒。`browser` 通过系统默认浏览器打开 |
| `image` | `path` 或 `url` | 在当前任务下方显示图片，可手动关闭 |

HTTP 地址支持 HTTP 和 HTTPS。`mode` 默认为 `direct`，`method` 默认为 `GET`。直连支持 `GET`、`HEAD`、`POST`、`PUT`、`PATCH`、`DELETE`，`body` 以 JSON 发送，`GET` 和 `HEAD` 无请求体。直连不跟随重定向，只显示请求结果。`browser` 仅支持 `GET`，使用浏览器自身的会话。如果需要复杂鉴权或消费响应内容，可以用 `message` 交给插件执行。

图片支持 PNG、JPEG、WebP，最多 8 MiB，宽高各最多 4096 像素。相对 `path` 按插件工作目录解析，`url` 可使用 HTTP 或 HTTPS。图片和网络请求在点击相应按钮后才加载或发起。

### `alarm.action`

白狐发给插件的按钮通知。收到后，插件可以继续处理服务端任务，再根据处理结果决定何时解除报警。

```json
{"jsonrpc":"2.0","method":"alarm.action","params":{"alarm_id":"job-42","button_id":"resume","message":{"operation":"resume","job_id":42}}}
```

### `alarm.clear`

解除当前任务中 ID 匹配的报警，移除按钮和图片。旧 ID 或已解除的 ID 可以重复发送，不影响当前报警。外部系统已处理报警时，仍由这个任务的插件通过自己的 stdio 连接发送这条消息。

```json
{"jsonrpc":"2.0","method":"alarm.clear","params":{"alarm_id":"job-42"}}
```

## 快速试用

把下面内容保存为 `alarm-plugin.ps1`，然后运行上面的「监控任务」。任务下方会显示文字和「确认」按钮。悬停文字可看详情，点击「确认」后，脚本会移除控件并上报完成。

```powershell
$utf8 = [System.Text.UTF8Encoding]::new($false)
[Console]::InputEncoding = $utf8
[Console]::OutputEncoding = $utf8

function Send-Rpc($method, $params) {
    $line = @{ jsonrpc = '2.0'; method = $method; params = $params } |
        ConvertTo-Json -Depth 10 -Compress
    [Console]::WriteLine($line)
    [Console]::Out.Flush()
}

Send-Rpc 'task.state' @{ state = 'working' }
Send-Rpc 'controls.set' @{
    items = @(
        @{ id = 'status'; type = 'label'; row = 1; column = 1; text = '等待确认'; hover = '点击确认后完成任务。' }
        @{ id = 'ack'; type = 'button'; row = 1; column = 2; text = '确认'; action = @{ type = 'message'; message = 'ack' } }
    )
}

while ($null -ne ($line = [Console]::ReadLine())) {
    $notice = $line | ConvertFrom-Json
    if ($notice.method -eq 'controls.action' -and
        $notice.params.id -eq 'ack' -and
        $notice.params.message -eq 'ack') {
        Send-Rpc 'controls.remove' @{ ids = @('status', 'ack') }
        Send-Rpc 'task.state' @{ state = 'done' }
        break
    }
}
```

协议规范见 [JSON-RPC 2.0](https://www.jsonrpc.org/specification)。
