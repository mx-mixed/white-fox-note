# 白狐标签项目约定

- 界面用布局和控件本身说明操作。需要补充说明时，用悬停提示，避免重复标签和常驻说明。
- 每次完成一批应用改动后，更新 `Cargo.toml` 和 `Cargo.lock` 中的应用版本，运行 `cargo fmt -- --check` 与 `cargo test --locked`。提交改动，将分支和对应的 `v<版本>` 标签推送到 GitHub。
- 从同一提交运行 `scripts/package-release.ps1`，构建并打包 Windows x64 发布版。在 GitHub Releases 发布 ZIP、变更说明和 SHA-256。核对 Release 已公开、标签指向该提交、远端附件校验值与本地一致。
- 每次发布 GitHub Release 后，在[白狐工具箱开发者门户](https://whitefox.byqm.com.cn/developers/#/)为现有应用 `whitefox.note` 更新到同一版本。填写 GitHub ZIP 的固定版本 HTTPS 下载直链、已核验的 SHA-256 和更新说明。预检通过后发布，核对版本已发布、已签名、原件复核通过且可在市场领取。需要登录时，把浏览器交给用户登录后继续。
