# Domain Docs

本项目为 **single-context** 仓库，领域术语、系统架构与关键技术决策统一维护在现有 `docs/` 文档体系中，不另建重复的 `CONTEXT.md` 或 `docs/adr/` 目录。

## 探索代码前的必读文档

按当前改动涉及的领域，先阅读对应的既有设计文档：

- **架构与模块边界**：`docs/architecture.md`、`docs/code-architecture.md`
- **关键技术决策（等效 ADR）**：`docs/decisions.md`（包含市场调研、选型理由与架构取舍）
- **界面、品牌与交互规范**：`docs/ui-design.md`
- **跨设备同步协议与安全模型**：`docs/sync-design.md`
- **截图捕获、编辑与钉图设计**：`docs/screenshot-design.md`
- **正式需求规格（Spec）**：`docs/specs/YYYY-MM-DD-<topic>.md`

## 术语与决策约束

- **复用既有术语**：在 Spec、测试名、提交说明和代码评审中，统一沿用上述文档与代码库中的既有概念（如剪贴条目、主面板、通用剪贴板、防回环守卫、版本向量、墓碑等），避免随意创造同义词。
- **显式暴露决策冲突**：若新设计或改动与 `docs/decisions.md` 或既有设计文档中的决策冲突，必须明确指出冲突点与重新讨论的理由，而不是静默覆盖。
- **文档同步**：涉及架构、同步协议、表结构、交互结构或关键决策的改动，按 `AGENTS.md` 完成标准同步更新对应的 `docs/*.md`。
