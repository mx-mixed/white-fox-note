# 白狐标签项目约定

- 界面用布局和控件本身说明操作。需要补充说明时，用悬停提示，避免重复标签和常驻说明。
- 每次完成一批改动后，更新 `Cargo.toml` 和 `Cargo.lock` 中的应用版本，运行 `cargo fmt -- --check` 与 `cargo test --locked`。提交改动，将分支和对应的 `v<版本>` 标签推送到 GitHub。
- 从同一提交运行 `scripts/package-release.ps1`，构建并打包 Windows x64 发布版。在 GitHub Releases 发布 ZIP、变更说明和 SHA-256。核对 Release 已公开、标签指向该提交、远端附件校验值与本地一致。
