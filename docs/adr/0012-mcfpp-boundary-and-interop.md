# ADR-0012: 与 MCFPP 保持产物级互操作，不合并编译器边界

- 状态:Accepted
- 日期:2026-12-18
- 实现状态:未实现 MCFPP 集成;当前只确定产品边界、学习范围和互操作约束。dpp `source` 配置管理、Modrinth/static 源候选解析、static index 抓取与 metadata cache 已实现。

## Context

MCFPP 是一个用 Kotlin 实现的数据包编程语言和编译器，当前版本 `0.2.0`，采用 GPL-3.0，依赖 JDK 25/Gradle/Kotlin。它包含:

- 面向对象的数据包语言、泛型、`data` 模板、lambda、向量、实体上下文、NBT 引用和 MNI/Kotlin 互操作;
- `mcfpp build`、`mcfpp test`、`mcfpp repl`、`mcfpp doc` 等作者工具链;
- `mcfpp-packages.json`、`mcfpp.lock`、`mcfpp-mni.lock` 与 Mcfpm/Maven 风格仓库;
- 预编译 MCFPP 库格式、source semantics、runtime ABI 和库提交/审查流程;
- `0.2.0` 起支持引用原版数据包/资源包，并按目标 Minecraft 版本处理 overlay。

这些能力与 dpp 有局部重叠:依赖声明、lock、`--locked`/`--offline`、仓库绑定和版本/overlay 处理。但 dpp 的职责不同:它管理 Minecraft 世界中的已有数据包，负责 lock/index、完整性、原子安装、`apply`、RCON 验证和回滚。dpp solver 已接入 Modrinth 与 `static` 源;MCFPP 的库依赖图仍不进入 dpp 世界求解。

## Decision

### 1. 产品层级保持分离

- **MCFPP 负责作者侧**:源码语言、编译、优化、标准库、MCFPP 库依赖和库发布。
- **dpp 负责世界侧**:已有数据包的来源解析、锁定、下载缓存、完整性检查、原子安装、加载顺序报告、apply/RCON 验证和回滚。
- 两者通过**标准数据包产物**互操作:例如 MCFPP/Beet 构建出普通 datapack 目录或 zip。dpp 可直接 `inspect` 已有 zip；缺少 `dpp.toml` 的目录需经薄适配生成 `dpp.toml` 后才能使用 `build-pack`，否则只能按普通 zip 处理。`static` 源和世界安装通过已接入的 source resolver 进入 dpp;MCFPP 自身不参与解析。

### 2. 不嵌入 MCFPP 编译器或库格式

- dpp 不嵌入 JDK 25、Kotlin、Gradle、MNI 或 MCFPP 编译器。
- dpp 不解析 `bin.mclib`、MCFPP 库二进制、AST、source semantics 或 compiler bridge 协议。
- MCFPP 的 MCFPP 库不是普通世界数据包；dpp 不把它当作可直接安装的 datapack。
- 如果未来需要从 MCFPP 工程获取产物，只做薄适配:读取其构建输出中的标准数据包，必要时生成 `dpp.toml`/zip 后交给 dpp，不解释 MCFPP 语言或库内部格式。

### 3. MCFPP 的版本/overlay 能力不复制到 dpp

- MCFPP 在编译期按目标版本选择标准库、`#if` 分支和 overlay 路径。
- dpp 不重新实现 Minecraft 资源加载器，也不编译/改写数据包内容。
- dpp 只在部署侧校验 `pack.mcmeta` 的格式范围、`supported_formats`/`overlays` 兼容性和目标世界 pack format；选择错误产物时报告明确诊断。

### 4. 许可证隔离

- MCFPP 是 GPL-3.0，dpp 是 MIT OR Apache-2.0。
- 不复制 MCFPP 源码到 dpp。
- 可以借鉴公开文档中的契约、测试思路和工作流，但实现保持独立。
- 进程级调用或产物级消费应与源码复制分开评估，保持许可证边界清晰。

### 5. 可借鉴但按 dpp 语义落地的部分

1. **版本目标与格式边界**:显式目标版本、版本化格式和明确拒绝旧/新不兼容输入。
2. **锁语义**:有效 lock 保留、声明变化才重新求解、`update` 才主动升级。
3. **仓库/绑定模型**:默认源、私有 file/static 源、显式绑定与歧义处理;但 dpp 保持 simple `static-json` + sha512，不引入 Maven/Gradle。
4. **发布审计**:`submit --dry-run` 风格的预检、clean tree、精确 commit/资产 digest、license 校验和发布清单。
5. **版本化格式**:仓库配置、metadata cache、lock/index 都应有 schema/versions 和明确拒绝策略。

### 6. 当前优先级不变

- `source` 配置到 solver 的接入已完成,支持 Modrinth 与 `static` 源;后续不得在文档或对比中混淆“source 配置管理”与“solver 已接入”的旧状态。
- `static` 源保持 dpp 自有 JSON + sha512 协议，不采用 MCFPP/Maven 库格式。
- MCFPP 仅作为作者工具链的上游参考和产物来源;不进入 dpp 的运行时依赖。

## Consequences

- dpp 保持纯 Rust 单二进制、无 JVM/Gradle 依赖和 datapack-only 边界。
- MCFPP 可以独立演进语言和库 ABI，不会破坏 dpp 的发布或求解。
- MCFPP 编译产物可以通过标准数据包路径进入 dpp，但 MCFPP 库依赖图与 dpp 世界数据包图不混合。
- MCFPP 库/MNI/编译器集成仍需单独实现;static/multi-source 求解已接入 dpp solver,继续绑定 dpp 自有 JSON + sha512 协议。
- GPL-3.0 与 MIT/Apache-2.0 的边界明确，避免许可证污染。

## Alternatives considered

- **把 MCFPP 库当 dpp 包**:需要理解编译期语义、MNI/JVM 运行时和库 ABI，违背 dpp 纯原版/单二进制边界。
- **让 dpp 嵌入 MCFPP 编译器**:引入 JDK 25、Kotlin、Gradle 和 GPL-3.0 依赖，扩大供应链和跨平台成本。
- **用 MCFPP 的库依赖图替代 dpp 世界包图**:两者求解时间和对象不同(MCFPP 编译期库 vs 世界部署期数据包)。
- **照搬 Maven/MNI 依赖模型**:dpp 的来源模型是 Modrinth/static 数据包源，保持轻量 JSON 即可。
- **把 MCFPP overlay 处理复制进 dpp**:Minecraft 自己按 `pack.mcmeta` 处理 overlay;dpp 只应校验和选择正确产物。

## References

- [MCFPP repository](https://github.com/MinecraftFunctionPlusPlus/MCFPP)
- [MCFPP 0.2.0 release notes](https://github.com/MinecraftFunctionPlusPlus/MCFPP/blob/v0.2.0/RELEASE-NOTES.md)
- [MCFPP CLI and package management](https://github.com/MinecraftFunctionPlusPlus/MCFPP/blob/kotlin-latest/docs/cli.md)
- [MCFPP library submission](https://github.com/MinecraftFunctionPlusPlus/MCFPP/blob/kotlin-latest/docs/library-submission.md)
- [MCFPP compiler architecture](https://github.com/MinecraftFunctionPlusPlus/MCFPP/blob/kotlin-latest/docs/compiler-architecture.md)
- [ADR-0011](0011-upgrade-and-compatibility-policy.md)
- [设计文档](../design.md)
