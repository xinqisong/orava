# Issue tracker: Local Markdown

本项目采用 **Local Markdown** 模式管理需求与规格文档，不走 GitHub Issues 或 triage 标签工作流。

## 存放规范

- 所有中等与复杂需求的正式 Spec 统一存放在 `docs/specs/YYYY-MM-DD-<topic>.md`，随 Git 提交留档。
- 若存在临时拆解或过程笔记，可放在仓库外的本地临时位置或对应 Spec 底部附录，不混入已冻结的验收条款。
- 本项目未启用 `triage` 技能，无需维护 `triage-labels.md` 或标签映射。

## 不可变与评审约束

- **开发期间不擅自修改 Spec 降低验收标准**：实现过程中若发现原设计有冲突、技术受限或需调整边界，必须先向维护者提出并确认，再显式修订对应 Spec。
- **`/code-review` 的 Spec 轴基准**：双轴并行评审时，Spec 轴直接以对应的 `docs/specs/YYYY-MM-DD-<topic>.md` 作为验收基准，逐条核对用户故事、接口契约、体验边界与 Out of Scope。

## 技能动作映射

- **当技能要求“发布到 issue tracker（publish to the issue tracker）”**：在 `docs/specs/YYYY-MM-DD-<topic>.md` 创建正式 Spec 文件（如目录不存在则自动创建）。
- **当技能要求“拉取相关任务 / Spec（fetch the relevant ticket / spec）”**：直接读取用户提供的 `docs/specs/*.md` 路径，或按当前分支/主题定位最新的对应 Spec 文件。
