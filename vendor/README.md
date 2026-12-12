# MarkdownEditor 组件

本项目集成了 Don-Moahskarton 的 [Slint MarkdownEditor 提案](https://github.com/Don-Moahskarton/slint/tree/32bcdbda27a429851e3730f1e20a0b20b1dac48f)。上游版本固定在提交 `32bcdbda27a429851e3730f1e20a0b20b1dac48f`。应用继续使用 Slint 1.19.1。

- `md-core` 来自上游 `internal/markdown`，采用 [Slint Royalty-Free 2.0](md-core/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md)。本地调整了依赖和图片尺寸计算，使用当前记事提供的图片解析接口，支持按界面选项替换匹配项，移除了 HTML 导出。
- `ui/markdown/markdown_editor.slint`、`ui/main.slint` 中的组件绑定和 `src/notes/view/controller.rs` 改编自上游 `ui-libraries/markdown`，采用 [MIT 许可](MarkdownEditor-MIT.txt)。主要改动包括中文界面、窄面板布局、中文输入、只读模式、链接和本地图片处理。
- `src/notes/view.rs` 负责白狐标签的会话管理、原生控件与排版视图同步、剪贴板、图片缓存。发布包的第三方声明包含上游许可。
