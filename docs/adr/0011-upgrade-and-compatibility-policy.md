# ADR-0011: 渐进式升级、版本来源优先级与真实服务器验证

- 状态:Accepted
- 日期:2026-12-18
- 实现状态:部分。26.4.1 内置映射、RCON 单帧发送、`source` 配置管理、Modrinth/static 多源候选解析、static index 抓取与 metadata cache 已实现；`--server-root` 读取 `version.json`、Modrinth rate-limit/ETag、Smithed 适配、`cargo-deny` 与依赖大版本升级尚未实现。

## Context

cachy2 的真实 Fabric 26.4.1 服务端验证暴露出两类问题:

1. **Minecraft 版本适配滞后**:内置 `RELEASE_FORMATS` 表没有 26.4.1，`dpp init` 无法自动识别 `data pack format 129.0`。官方 `version.json` 实际位于 `server.jar`/`client.jar` 内，包含 `pack_version.data_major/data_minor`。
2. **RCON 协议差异**:Minecraft 26.4.1 的 RCON 服务端在长度字段与 payload 分多次 TCP write 到达时会关闭连接；dpp 已改为单次写出完整 frame。

外部生态同时存在以下约束:

- Modrinth API 当前为 v2（文档版本 2.7.0），限制 300 requests/minute/IP，要求可辨识 User-Agent，并返回 `X-Ratelimit-*` 响应头；未来 v3 尚未作为当前 API 承诺。
- Smithed API v2 的 `PackVersion` 包含 `downloads`、`dependencies`、`supports`，但当前 Data Types 未提供 checksum 字段，不能把 Smithed 响应当作完整性证明。
- Nitrolaunch 等完整 launcher 已覆盖多实例、Modrinth/Smithed、Weld 和 GUI；dpp 不应复制其产品范围。
- Rust crate 当前有多个大版本可升级（`reqwest 0.12→0.13`、`zip 2→9`、`toml 0.8→1.x`），而 `pubgrub 0.4.0` 仍是当前版本。

## Decision

### 1. 升级按可验证的小步进行，不做一次性大改

- 当前 main 已包含 `source` 配置管理、Modrinth/static 多源候选解析、metadata cache、26.4.1 映射和 RCON 修复；下一 patch release 先发布这些兼容增量。
- `v0.2.0` 继续稳定多源求解并接入 `cache clean` 等后续能力。
- Rust crate 大版本升级单独分支、单独验证，不与功能版本混合。
- 每个 release 必须通过 Linux/Windows/macOS CI 和 `--locked` 测试。

### 2. Minecraft pack format 的权威来源优先级

按以下顺序解析 data pack format:

1. 用户显式 `--pack-format`。
2. 本地 `server.jar`/`client.jar` 内 `version.json` 的 `pack_version.data_major/data_minor`。
3. 随 dpp 发布的内置 `RELEASE_FORMATS` 表。

计划增加 `dpp init --server-root <dir>`，优先读取 `<server-root>/server.jar` 和 `<server-root>/versions/<version>/server-*.jar`。`init` 无法读取 jar 时才回退内置表；内置表不作为唯一事实来源。

### 3. Modrinth 继续使用 v2，先补协议健壮性

- 在 v3 GA 前不迁移 API 路径。
- 增加 `X-Ratelimit-Limit/Remaining/Reset` 解析和 429 退避。
- metadata cache 增加 ETag/Last-Modified/条件请求。
- 多版本解析优先使用批量接口，减少每项目 N+1 请求。
- 预留 API 410/deprecation 错误提示，避免未来 v3 迁移时静默失败。

### 4. Smithed 适配后置，且必须本地计算哈希

- Smithed 只在 `source` 配置和 static-json 稳定后作为额外源接入。
- `PackVersion.downloads.datapack` 下载后由 dpp 本地计算 `sha512`。
- 不得把 Smithed API 返回的 URL 或字段当作 checksum/签名。
- 依赖元数据只作为候选提示，不假设依赖图完整。

### 5. 依赖和工具链升级边界

- `pubgrub 0.4.0` 保持当前版本，不此时升级。
- `clap`、`serde_json`、`thiserror` 等兼容小版本可单独升级。
- `reqwest`、`zip`、`toml` 的大版本升级单独进行，逐个验证 API 兼容和跨平台行为。
- 不为依赖升级无理由提高 MSRV；先验证实际最低 Rust 版本，再更新 `rust-version`/toolchain 策略。
- 先接 `cargo-deny`（许可证、advisory、来源、重复依赖），再考虑迁移到 cargo-dist；当前自定义 release workflow 已覆盖四平台和 SHA-256。

### 6. 真实服务器验证必须可重复，且默认隔离

- 真实 Minecraft 测试使用临时目录、非生产端口、独立 RCON 端口和临时世界。
- 不修改线上世界；测试结束必须停止服务器并清理。
- cachy2 验证发现的问题应沉淀为 opt-in 回归流程，而不是依赖手工记忆。
- 跨包路径审计遵循 Weld 的合并语义，不把所有同名文件都判为硬冲突。

### 7. 不跟随完整 launcher 的产品化

不把 TUI、完整实例/账户系统、全局资源包、Weld 默认合并或 `level.dat` 自动写入作为升级前置条件。dpp 保持 world lock、原子事务、离线复现、apply/RCON 验证和 datapack-only 边界。

## Consequences

- 新 Minecraft 版本不再要求用户立刻等待 dpp 发版；读取本地 server jar 即可得到准确 pack format。
- `v0.1.2` 可以快速发布当前真实服务器修复，不把多源/依赖升级风险绑在一起。
- Modrinth v2 继续工作，同时为 v3 和限流提供迁移缓冲。
- Smithed 支持不会引入不可验证的供应链假设。
- 依赖大版本升级成本可见、可回滚，不会与功能回归混淆。
- 真实服务器测试仍需 opt-in 环境；CI 不能完全替代 cachy2 类真实节点。

## Alternatives considered

- **一次性升级所有 crate + 多源 + Smithed**:改动面过大，无法区分协议、求解器和网络回归。
- **只维护内置 pack format 表**:每次 Minecraft 更新都要等 dpp 发版，26.4.1 已验证会直接失败。
- **直接把 Smithed 当 Modrinth 一样处理**:缺少 checksum 字段，违反 lock/完整性原则。
- **立即迁移 Modrinth v3**:当前官方文档仍以 v2 为主，迁移收益不足。
- **把 dpp 扩成完整 launcher**:与 Nitrolaunch 等重叠，削弱 datapack/world lock 的差异化。
- **现在就迁移 cargo-dist**:当前自定义 release workflow 已满足四平台二进制、校验和和 smoke 要求，迁移收益低。

## References

- [Minecraft Wiki: version.json](https://minecraft.wiki/w/Version.json)
- [Modrinth API Overview](https://docs.modrinth.com/api/)
- [Smithed API Data Types](https://docs.smithed.dev/api/data-types/)
- [Smithed API Routes](https://docs.smithed.dev/api/routes/)
- [Smithed Weld](https://docs.smithed.dev/weld/)
- [Nitrolaunch](https://github.com/Nitrolaunch/nitrolaunch)
- [crates.io: pubgrub](https://crates.io/crates/pubgrub)
- [crates.io: reqwest](https://crates.io/crates/reqwest)
- [crates.io: zip](https://crates.io/crates/zip)
- [crates.io: toml](https://crates.io/crates/toml)
- [cargo-dist](https://github.com/axodotdev/cargo-dist)
- [设计文档](../design.md)
- [可行性分析](../feasibility.md)
