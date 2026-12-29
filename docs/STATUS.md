# STATUS：单一事实表

本页是仓库状态的**唯一权威口径**，其它文档（根 `README.md`、`docs/README.md`、各 ADR）引用本页结论，不再各自维护状态表。

**图例**

- **已验证**：在真机或真实进程中实际跑过，且有验收文档记录（`docs/acceptance/`）。
- **已实现未真机**：代码与离线测试通过，但只在 Mock / fixture 上验证。
- **未实现**：接口层显式 `unsupported_*` 或完全不存在。
- 「真机」= Windows 11 + MuMu 12（固定 `1280×720`）与 Windows 11 + 《明日方舟》PC 原生客户端（`pc_window:明日方舟`，`1269×713`，`foreground_only`）+ 国服客户端。

---

## 1. 关键数字（只在本页维护）

| 指标 | 数值 | 来源 / 校验命令 |
| --- | --- | --- |
| 版本里程碑 | **v0.2.0**（开发收口中；已发布 tag `v0.1.0`） | 当前分支 `feat/pc-full-daily-closure` @ `edabddb`；Release 工作流见 `.github/workflows/release-windows.yml` |
| 真机验证平台 | **双平台**：Win11 + MuMu 12（`1280×720`）与 Win11 + 《明日方舟》PC 原生客户端（`pc_window:明日方舟`，`1269×713`，`foreground_only`） | `docs/acceptance/`；PC 全栈验收见 [`acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md`](acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md) |
| JSON Schema 数量 | **15** | `schemas/*.schema.json`；`cargo run -p xtask -- schemas --check` |
| MCP 工具总数 | **28** | `crates/maa-mcp/src/policy.rs` 的 `ToolDef` 表 |
| MCP 默认只读模式暴露工具 | **18**（17 个 `Read` + 1 个 `Safety`） | `ToolClass::enabled`；`cargo run -p maa-mcp` |
| MCP 受控写（`--allow-write`） | **25**（18 + 7 个 `Write`） | 同上 |
| MCP 直写（再加 `--direct-write`） | **27**（25 + 2 个 `Direct`） | 同上；daemon 侧还需 `--direct-input` |
| MCP 配置补丁（再加 `--allow-config-patch`） | **26**（25 + 1 个 `ConfigPatch`；与 `--direct-write` 叠加时为 28，即全部工具） | 同上；daemon 侧还需 `--ai-allow-config-patch` |
| hash-manifest 受控文件 | **24** | `docs/release/hash-manifest.json`；`cargo run -p xtask -- hash-manifest --check` |
| hash-manifest pins | **3**（onnxruntime / opencv / resource） | 同上 |
| 资源快照规模 | 91 文件 / **4076 节点** / **2918 模板** | 快照 `bf524a2`（CN）；`cargo run -p xtask -- validate-resource --json` |
| 资源校验结果 | 0 error / 285 warning（warning 全带 `json_path`） | 同上 |
| OCR 离线评估 | 95/95 = 100%（门槛 98%） | `cargo run -p xtask -- ocr-eval` |
| 模板匹配回归 | 54 例对照 cv2 4.11.0 oracle，分数差 ≤ 6e-6 | `testdata/template_fixtures`、`tools/gen_template_fixtures.py` |
| P0-SEC 离线测试 | 170 tests 通过 | `cargo test -p maa-core` 等 |
| CI | **4 个 job**：`ci hygiene` / `linux` / `windows` / `desktop-windows` | `.github/workflows/ci.yml`；[`52112222539`](https://github.com/Yi41/maa-rs-community/actions/runs/52112222539)（`main` @ `2c6bdd2`，4/4 通过；历史 3-job 基线 [`51083196296`](https://github.com/Yi41/maa-rs-community/actions/runs/51083196296) @ `1fcd896`） |

---

## 2. 任务覆盖

| 任务 | 状态 | 验证级别 | 说明 |
| --- | --- | --- | --- |
| `StartUp` | 已实现 | **真机 PASS** | 闭包含 `StartWithSanity` 等；92 条 trace / 21 unique 节点 / `unsupported=0`；连续 3 次重置后重跑 PASS；GUI 侧 122 条 trace 磁盘与内存一致 |
| `Award`（默认领奖） | 已实现 | **真机 PASS**（MuMu `1280×720` + PC `1269×713`） | CLI 43 条 trace；GUI 勾选 / 运行 / 停止 PASS；2026-12-23 真机普通日常/周常单次复验 `run-1797960090998-01`：`completed / completed`、10 条 trace、accepted 7 次，仅 `ReceiveAward`/`CloseTaskAward*`/`WeeklyTask`/`AwardFinished`，无活动/付费入口；合成玉 `30990→31490`（+500 普通周常奖励）、理智 `201→201`、源石 `1192→1192` 不变，`grants=0`；2026-12-27 Win11 PC 原生 `1269×713` 验收（缺陷收敛基线 `0 P0 / 0 P1 / 0 P2`，`8fed018` 修复 `rectMove` 宽高替换语义后）：`run-1798367565222-01` `completed / completed`、28 条 trace、`5/5` 点击 accepted（见 [`acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md`](acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md)）；只接受空参数 `{}`，非空参数显式 `unsupported` |
| `AwardInspect`（`award:inspect`） | 已实现 | **离线 PASS + Win11 真机只读 PASS（含大厅自动只读导航）** | 2026-12-22 大厅自动只读导航 `run-1797957278853-01`：`completed / award_inspected`、3 条 trace（`TaskDefault` 1 次导航点击、`WeeklyTask`、`AwardClaimState`）、`claimable=true`、未领奖、仅 `award:inspect` 审计；离线 `inspect_nav` PASS。 只读已打开任务页的当前标签，判断是否可领取；零点击、不领取，其他界面 fail-closed。门禁与单元测试通过；Win11 真机只读：日常页 `run-1797920875660-03`（`claimable=true`、`section=other`、`pageScore=0.95097`、`buttonScore=0.97388`）、周常页 `run-1797920906648-04`（`claimable=false`、`section=weekly`、`pageScore=0.91375`、`buttonScore=0.11898`）、大厅 `run-1797920831951-01` 失败关闭（`UnknownSurface`、1 trace `action=null`）、150ms 过渡帧 `run-1797920973772-06` 失败关闭（`WeeklyTask 0.7131 < 0.8`，未误报 `false`）、领取弹窗打开 `run-1797929382399-01` 失败关闭（`blocked_node / UnknownSurface`、`WeeklyTask.png 0.41414 < 0.8`、`action=null`、`dispatch_status=not_sent`，未误判可领取、未点击），均零点击；`maa-agent plan` 只生成只读 `AwardInspect` 步（`plan_hash=8eda34b060fc10abc001abb621984b4381a87df33dce371688cccaba686dff28`，`verdict.ok=true`）。2026-12-23 再验 `run-1797960051715-01`：从大厅只读导航 `completed / award_inspected`、3 条 trace、`claimable=true`，截图确认仅普通日常/周常任务徽标；未领奖。未验证：列表/按钮未加载完的精确帧，见 [`acceptance/m2-award-inspect-slice.md`](acceptance/m2-award-inspect-slice.md) |
| `Mission`（接口层任务类型） | 已映射 | **真机 PASS** | 接口层映射到 `Award` 默认领奖路径，不改上游资源 |
| `Fight`（上游通用/多关闭包） | 未实现 | 静态矩阵 + `unsupported` 语义已核对 | 上游聚合任务名 `Fight` 在 `task.catalog` 中仍未实现，`task.append` 显式拒绝 `unsupported_capability` / `task:consuming`，不静默降级；单关最小切片见下方 `FightInspect` / `FightStart`，v0.2.0 通用关卡/资源本切片见 `GenericFight` |
| `FightInspect`（`fight:inspect`） | 已实现 | **真机 PASS**（MuMu 1-7 + PC `1269×713`） | 只读 `Completed / fight_ready`，2 条 trace（`StartButton1`、`UsePrtsSuccessCheck` 均为 `action=None`），零点击、`dispatched_total=0`、`fight:inspect` 单次预算审计 `used_count=0` / `remaining=63`；`trace.jsonl` 与 `trace.query` 2 行逐行一致（B2 `run-1797869888593-01`，`3d05d2f`；B6 复验 `run-1797884821282-02`）；2026-12-27 Win11 PC 原生 `1269×713` 验收：代理锁定 `run-1798369217883-03` 以 `agent_not_ready` fail-closed 零点击，代理启用 `run-1798372187223-04` `completed / fight_ready`（`UsePrtsSuccess.png` `0.9166`），见 [`acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md`](acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md) |
| `FightStart`（`fight:start`） | 已实现 | **真机 PASS**（固定 1-7：MuMu + PC `1269×713`） | B2 人工详情页单次 PASS。B6 新增自动安全导航 `CloseAnno → TerminalDefault → GoLastBattle`。**Hardening**（合并两份审计）：返回阶段仅正向确认 `EndOfAction` 才点 `ClickCorner`（`ClickCornerAfterPRTS` 不再因黑加载图标派发；未知弹窗/空白只轮询，10s 超时 `blocked_node` 零点击）；费用整串严格 `^[-−][1-9][0-9]*$`、范围 `1..=30` 且固定 1-7 必须恰好 6；理智对 `cur/max` 严格校验；标题白名单 `1-7`/`OPERATION` 合法尾缀；`CloseAnno` 单 run 最多 1 次；严格模板集合不接受任意 `any`；`StartButton2` preDelay 后重抓帧复查弹窗/按钮；`StartButton1` 按局扣 1 次且 `max_runs=1`（参数仅 `{}` / `{"max_runs":1}`）；消耗类 grant 绑定当前 lease/epoch，禁止 `any`/`persistent`，换租约/重启/kill switch 后失效。真机复验 `run-1797895561201-01`：`Completed / fight_completed`、14 条 trace、6 次 accepted 点击、理智 `84→79`（战斗消耗 6 + 自然回复 1）；2026-12-22 人工在场 CLI 单次复验 `run-1797933103665-03`：`completed / fight_completed`、11 条 trace、4 次 accepted 点击（详情页起步，无导航点击），战前/战后 `SanityInspect` `182/201 → 177/201`（-6 战斗消耗 +1 自然回复），`subject=cli` time_window grant `used_count=4/16` 用后立即 revoke 且有效 grant=0、源石 `1192→1192` / 合成玉 `30990→30990` / 加急 `1→1` / 招募许可 `52→52` / 信用点 `59→59` 不变、LMD `+72` 战斗掉落；grant `used_count=6/16` 后立即 `policy.revoke` 有效 `grants=0`；2026-12-27 Win11 PC 原生 `1269×713` 验收（`2c6bdd2` 扩宽 `FIGHT_STAGE_TITLE_ROI` 左边界后）：修复前 `run-1798372198911-05` `"STION 1-7"` 零点击拦截，修复后 `run-1798372553282-01` `completed / fight_completed`、13 条 trace、`5/5` 点击 accepted、`FightStageTitle` `"OPERATION 1-7"`、`FightSanityGuard` `"196/201 \| -6"`，战后大厅 `SanityInspect` `190/201` 精确 `-6`，授权结束后撤销（`active_grants=0`，见 [`acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md`](acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md)）；1800ms 标为过渡方案，待办见覆盖文档 §7；整帧离线守卫含 `PrtsErrorConfirm`、`FightMissionFailed`（真实 OCR 夹具）、`AbandonAction`、`OfflineConfirm`、未知弹窗与 `agent_not_ready`，均零后续点击/不自动重试、不自动吃药碎石/换队/选关/连续代理；M7 安全闭环起 fight:start 最终设备写入由 daemon Policy 强制核对 grant 的 `plan_id`/`plan_hash`/`stage=1-7`/`sanity_cost=6`/`sanity_floor`/`max_runs`/`count`、当前 AI lease/epoch、每次 `SanityInspect` daemon checkpoint（TTL 120s、绑定 plan/epoch/run、`current >= floor + 6`）及新鲜开战前读数；缺失/不匹配/过期/复用/未绑定 run 均零点击 fail-closed；跨层测试 `fight_safety_closure.rs` 离线 PASS，多局真机未验证；详见 [`acceptance/m2-fight-coverage.md`](acceptance/m2-fight-coverage.md) |
| `GenericFight`（`fight:start`） | 已实现 | **已实现 + 离线跨层测试 PASS（待自然真机复验）** | v0.2.0 PC-first 通用关卡/资源本/活动导航与单/多局战斗切片（`crates/maa-task/src/slices/`、`crates/maa-core/src/pc_tasks.rs`）；不碎石、不吃药、不换队、代理失败/红线弹窗即停；`6b8bd4d` / `16b7a67` 修复 `ClickCorner` `specificRect` 映射、`TerminalDefault` 模板冲突与关卡 ROI |
| `SanityInspect`（`sanity:inspect`） | 已实现 | **真机 PASS**（MuMu 1-7/大厅 + PC `1269×713` 大厅） | 离线/门禁与 CI 通过；Win11 1-7 详情页真机只读 `run-1797909510422-01`：`Completed / sanity_inspected`，`117/201`，3 条 trace 全部 `action=null`，零点击；2026-12-22 大厅真机只读 `run-1797947120868-01`：`201/201`、`sanityLayout=lobby`、3 条 trace（`TerminalDefault`/`InfrastDefault`/`SanityOcr`）全部零点击；2026-12-27 Win11 PC 原生 `1269×713` 大厅只读 `run-1798362570605-01`（`201/201`）与战后 `run-1798372613598-02`（`190/201`），均零点击（见 [`acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md`](acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md)）；两处 `maa-agent state` 均为 `observed`，`plan --goal examples/agent/spend-sanity.json` 解除 `spend_sanity` 阻塞（仍只规划 1 局并给出人工 grant 草案）；其他界面 fail-closed，见 [`acceptance/m2-sanity-slice.md`](acceptance/m2-sanity-slice.md) |
| `Recruit`（上游通用/多槽位闭包） | 未实现 | 静态矩阵 + `unsupported` 语义已核对 | 上游聚合任务名 `Recruit` 在 `task.catalog` 中未实现，`task.append` 显式拒绝 `unsupported_capability` / `task:consuming`，不静默降级；单槽位最小切片见下方 `RecruitInspect` / `RecruitStart`，v0.2.0 多槽位切片见 `RecruitAuto` |
| `RecruitAuto`（`recruit:start`） | 已实现 | **已实现 + 离线跨层测试 PASS（待自然真机复验）** | v0.2.0 多槽位公开招募收菜与普通标签 `09:00` 派发切片（`crates/maa-task/src/slices/recruit_auto.rs`）；冻结 M2 `RecruitStart` 单槽位切片保持不变；扫描 4 个标准 2×2 槽位、硬红线标签（高资/资深）与稀有 4★/5★ 标签零点击退回人工复核、任意写前强制实时 OCR 验证 `09`/`00`、每帧监听加急/刷新/抽卡/源石/掉线弹窗 fail-closed |
| `RecruitInspect`（`recruit:inspect`） | 已实现 | **真机 PASS（含大厅自动只读导航）** | 2026-12-22 大厅自动只读导航 `run-1797957236831-01`：`completed / recruit_inspected`、4 条 trace（`RecruitDefault`、`RecruitOverviewSlot` 两次导航点击、`FromRecruitTagsPage`、`RecruitTags`）、2 次导航点击、零招募开始点击、仅 `recruit:inspect` 审计；离线 `inspect_nav` PASS。 只读 `Completed / recruit_inspected`，2 条 trace（`FromRecruitTagsPage`、`RecruitTags` 均无 action），输出 5 个普通标签与推荐组合、`manualReviewRequired=false`，零点击、`dispatched_total=0`、`recruit:inspect` 单次预算审计 `used_count=0` / `remaining=63`；`trace.jsonl` 与 `trace.query` 2 行逐行一致（`run-1797874992882-01`，见 [`acceptance/m2-recruit-slice.md`](acceptance/m2-recruit-slice.md)） |
| `RecruitStart`（`recruit:start`） | 已实现 | **真机 PASS**（单槽位单次） | 未授权在蓝勾点击前 Ask 拒绝（`permission_or_policy`、`rejected_total=1`、零点击、零许可）；绑定 `subject=cli` 的 `scope=session`、`budget.count=2` 授权后单次运行 `Completed / recruit_started`（3 条 trace，仅 `RecruitConfirm` `ClickSelf accepted` 1 次点击，`in_flight_unknown=0`），随后立即 `policy.revoke` 有效 `grants=0`、`used_count=1/2`；槽位进入倒计时 `00:59:52`，许可 `47→46`，源石/合成玉/加急未变化（`run-1797875026025-03`）；2026-12-23 自然槽位复验：两可用槽位均含稀有标签“新手”，`RecruitStart` `run-1797960426758-01` 在 `RecruitTags` `blocked_node / rare_tag_manual_review`、零点击、`accepted=0`、`grants=0`、许可 `53→53` 不变，未刷新/未加急（见 [`acceptance/m2-recruit-slice.md`](acceptance/m2-recruit-slice.md)）；M3 日常收口已离线实现：Policy `policy.json` 持久化每日普通招募许可账本（单 run 只计 1 次、每日最多 2 个 run，重启不重置），普通标签只输出内置优先级前 3 推荐且不点击标签芯片，高资/资深/稀有（支援/削弱/快速复活/控场/爆发/召唤/元素/支援机械/新手）继续 fail-closed；M7 安全闭环已离线补齐（`fix/daily-mvp-safety-closure`）：`RecruitStart` 在执行前必须由 daemon task 通过 vendor `RecruitTimerH`/`RecruitTimerM` 资源 ROI 严格 OCR 证明当前恰为 `09` 时 `00` 分（缺失/失败/多行/非 9h 秒零写），仅在证据通过后进入人类授权流程；`recruit_time_verified` 由 `RecordingSurface` 内部 proof 写入 `PolicyRequest`，AI 无 proof 被 Policy 拒绝；真机 9h 样本仍未验证 |
| `Mall`（上游通用/多物品种类闭包） | 未实现 | 静态矩阵 + `unsupported` 语义已核对 | 上游聚合任务名 `Mall` 在 `task.catalog` 中未实现，`task.append` 显式拒绝 `unsupported_capability` / `task:consuming`，不静默降级；信用商店切片见下方 `MallInspect` / `MallBuyCredit` 与 v0.2.0 `MallAuto` |
| `MallInspect`（`mall:inspect`） | 已实现 | **真机 PASS**（MuMu + PC `1269×713`，含大厅自动只读导航） | 2026-12-22 大厅自动只读导航 `run-1797957258559-01`：`completed / mall_inspected`、4 条 trace（`MallDefault` 与 `CreditStoreOcr` 两次导航点击、`CreditStoreOcr` 页签正向确认、`CreditShop-CreditOcr` 余额 `119`）、零购买点击、仅 `mall:inspect` 审计；离线 `inspect_nav` PASS。2026-12-27 Win11 PC 原生 `1269×713` 验收 `run-1798368908378-02`：`completed / mall_inspected`、4 条 trace、`2/2` 导航点击、信用点 `14/300`、`soldOutVisible=true`、`purchasable=false`，安全跳过购买（见 [`acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md`](acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md)）。只读 `Completed / mall_inspected`，2 条 trace（`CreditStoreOcr`、`CreditShop-CreditOcr` 均无 action），识别信用点 `679` 与商品/购买按钮/售罄/信用不足状态，零点击、`dispatched_total=0`、`mall:inspect` 单次预算审计 `used_count=0` / `remaining=63`；`trace.jsonl` 与 `trace.query` 2 行一致；购买后复验余额 `629`（`run-1797876684837-01` / `run-1797877000468-03`，见 [`acceptance/m2-mall-slice.md`](acceptance/m2-mall-slice.md)） |
| `MallBuyCredit`（`mall:buy_credit`） | 已实现 | **真机 PASS**（单次信用点购买） | 未授权在 `CreditShop-BuyIt` 前 Ask 拒绝（`permission_or_policy`、零点击）；人工 `subject=cli` / `scope=session` / `budget.count=1` 授权后选中普通材料“聚酯（×2，50 信用点）”单次运行 `Completed / mall_purchased`（3 条 trace，仅 `CreditShop-BuyIt` `ClickSelf accepted` 1 次点击，`CreditShop-Bought` 只读终止无二次点击，`in_flight_unknown=0`），立即 `policy.revoke` 有效 `grants=0`、grant `used_count=1/1`；信用点 `679→629`，源石/合成玉/凭证/付费/加急/刷新零触发（`run-1797876942324-01` / `run-1797876955939-02`）；2026-12-23 复验 `run-1797960365453-01`：普通材料“碳素 ×3”售价 50 信用点，`completed / mall_purchased`、3 条 trace、仅 `CreditShop-BuyIt` 1 次 accepted 点击、`CreditShop-Bought` 只读终止，grant 用后立即 revoke（`active=0`），信用点 `119→69`，理智 `201/201`、源石 `1192`、合成玉 `31490`、招募许可 `53`、加急未变（见 [`acceptance/m2-mall-slice.md`](acceptance/m2-mall-slice.md)）；M1 已补齐 `MallBuyCredit` 商品详情步骤：overview 只对普通材料白名单且可读价格 ≤50 信用点的商品点开详情（导航仅 `mall:inspect`），详情浮层二次 OCR 复核商品名、现价、CreditPoint 货币图标、BuyIt/售罄/余额后才允许一次 `mall:buy_credit` 购买；加急许可商品、价格超限、未知货币、未知界面、低置信度均零点击 fail-closed（离线 `mall_slice.rs` 6 tests PASS，自然商品详情真机待验证）；M7 安全闭环起已验证商品详情价格经 daemon task 内部 `WriteAuthorization::MallCreditPurchase { product, price }` 进入 `RecordingSurface` 与 Policy（`cost_units=price`、白名单 13 项普通材料、单价 1..=50、每日累计 ≤100，committed+pending 并发预留、command_id 幂等、持久化每日账本；跨层测试 `mall_cross_layer_validated_price_enforces_daily_budget_and_persistence` 离线 PASS，真机未验证） |
| `MallAuto`（`mall:buy_credit`） | 已实现 | **已实现 + 离线跨层测试 PASS（待自然真机复验）** | v0.2.0 每日免费信用点领取 + 多件白名单普通材料购买切片（`crates/maa-task/src/slices/mall_auto.rs`）；**仅人类授权可用（AI 拒绝）**，单件 `≤200`、每日累计 `≤500` 信用点（`MALL_AUTO_MAX_UNIT_PRICE` / `MALL_AUTO_DAILY_CREDIT_CAP`），详情页二次复核商品名/价格/`CreditPoint`/售罄/余额，不触碰加急/付费/刷新 |
| `Infrast`（上游通用/聚合任务名） | 未实现 | 静态矩阵 + `unsupported` 语义已核对 | 上游聚合任务名 `Infrast` 在 `task.catalog` 中仍标为 `unsupported`（`task_capability("Infrast") == "task:consuming"`），`task.append` 显式拒绝、不静默降级；基建能力已按显式切片拆分为下方 `InfrastInspect` / `InfrastCollect` / `InfrastShift` |
| `InfrastInspect`（`infrast:inspect`） | 已实现 | **真机 PASS（含大厅自动只读导航）** | 2026-12-22 大厅自动只读导航 `run-1797957296637-01`：`completed / infrast_inspected`、2 条 trace（`InfrastDefault` 1 次导航点击、`InfrastEnteredFlag`）、零换班/零领取、仅 `infrast:inspect` 审计；离线 `inspect_nav` PASS。 只读 `Completed / infrast_inspected`，1 条 trace（`InfrastEnteredFlag` matched `0.9707`，`action=null`），零点击/零换班、`dispatched_total=2` 仅来自导航两次单点、`infrast:inspect` 单次预算审计 `used_count=0` / `remaining=63`；输出 `roomsDetected=["dorm","office","reception","processing"]`，`operators` / `roomShift` / `customInfrast` / `productionRooms` 显式 `unsupported_feature`；`trace.jsonl` 与 `trace.query` 1 行一致；脱敏诊断包 0 泄漏（`run-1797877869615-01`，见 [`acceptance/m2-infrast-slice.md`](acceptance/m2-infrast-slice.md)） |
| `InfrastCollect`（`infrast:collect`） | 已实现 | **Win11 PC 真机 PASS（单轮 `6→2`）+ 多分类 toast 复检修复离线 PASS（待自然真机复验）** | 独立 Ask 权限（不扩大 `infrast:inspect`）；从大厅经双锚点进入基建概览，无通知零点击 `infrast_nothing_to_collect`；仅有通知时点击已确认 `InfrastNotification`，再严格确认 `InfrastReward` 一键收取面板 OCR 后单次收取，必要时确认 `ItemObtainedIcon` 弹窗并点击已确认空白退出区；2026-12-27 Win11 PC 原生 `1269×713` 验收 `run-1798368846544-01`：`completed / infrast_collected`、5 条 trace、`4/4` 点击 accepted（临时授权结束后撤销），铃铛红点 `6 → 2`（单轮制造 toast 短暂遮挡贸易站，见 [`acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md`](acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md)）；`a1d223b` 已补齐多分类收取与 toast 消散后复检（离线单测 PASS，多分类全清待自然真机复验） |
| `InfrastShift`（`infrast:collect`） | 已实现 | **已实现 + 离线跨层测试 PASS（待自然真机复验）** | v0.2.0 基建排班与换班引擎（`crates/maa-task/src/infrast_schedule.rs`、`infrast_shift.rs`、`infrast_shift_live/`、`infrast_shift_driver.rs`）：支持社区 MAA / 一图流 `custom_infrast` JSON 导入、`243`/`153`/`252`/`333` 布局、多班次 `period` 与轮转持久化（`infrast_shift_state.json`）、心情阈值宿舍轮换/驱逐（严禁触碰训练室）、前后置定向 `AccelerateRoom` 无人机加速、严格零点击只读预演 RPC `infrast.preview_shift` 与预检确认；`automation` 下使用最小权限有界 `infrast:collect` grant |
| `Annihilation`（`fight:start`） | 已实现 | **已实现 + 离线跨层测试 PASS（待自然真机复验）** | v0.2.0 每周剿灭切片（`crates/maa-task/src/slices/annihilation.rs`）：PRTS 代理卡优先（默认 `use_proxy_card=true`、`allow_full_battle=false`），无代理卡时干净跳过（`annihilation_no_proxy_card_skipped`）；每周合成玉满额（`cur >= max && max >= 1200`）或低于 `min_remaining_sanity` 停机；碎石/吃药/失败/掉线/撤退红线零点击中止 |
| `DailyRun`（`task:consuming`） | 已实现 | **已实现 + 离线跨层测试 PASS（待自然真机复验）** | v0.2.0 持久化日常编排执行器（`crates/maa-core/src/pc_tasks.rs`、`crates/maa-task/src/daily_orchestrator.rs`）：串接日常切片与检查点，逐项过 Policy 门禁，跳过/失败如实记录 |
| `InfrastInspect` 通知图标字段 | 已实现 | **离线 PASS + Win11 真机只读 PASS** | 新增 `notificationVisible` / `notificationScore`，只表示是否看到右上角通知图标，不代表有东西可收；读不清为 `null`，不影响原有结果。Win11 真机只读：有通知 `run-1797921085626-08` `notificationVisible=true`、`notificationScore=0.95389`、零点击；无通知 `run-1797930301012-03` `completed / infrast_inspected`、`notificationVisible=false`、`notificationScore=0.19839`、1 条 trace `action=null`、零点击，未误报；`maa-agent state` 中 `infrast.notification_visible` 为 observed（带 source/confidence） |
| `MailInspect`（`mail:inspect`） | 已实现 | **真机 PASS**（无红点早退 + 自然红点 `mail_present`） | 无红点大厅安全早退 `completed`，零点击、零 `mail:claim` 请求、`dispatched_total=0`（`run-1797860991545-01`，`5a293d6`）；2026-12-22 自然红点出现后 `run-1797947678342-02`：`completed / mail_present`，5 条 trace，`Mail` `0.98579` 仅 1 次导航点击进入邮箱，`ReceiveMail` `0.95425` 只观察 `action=null`、零领取点击，`trace.jsonl==trace.query`；2026-12-23 自然红点复验 `run-1797959748183-01` 同样 `completed / mail_present`、5 条 trace、1 次导航点击、零领取，截图 `c-after-mail-inspect.png` 未读仍为制作组通讯 200 合成玉 |
| `MailClaim`（`mail:claim`） | 已实现 | **真机 PASS**（无红点早退 + 自然红点未授权 Ask 拒绝）；M4 奖励文本守卫离线 PASS（4 tests：普通/活动安全奖励允许，源石/合成玉/加急/删除/忽略/未知跳过零写）；M7 安全闭环起 **OCR 缺失/初始化失败/OCR 失败/超时/空结果/部分识别/歧义奖励/未知奖励/源石/合成玉/加急/删除/忽略全部 fail-closed，零设备写**，生产路径不再存在 `ctx.ocr=None` 合成夹具回退；旧合成测试夹具仅保留在显式测试场景且 claim 守卫拒绝无 OCR 入口；真实任务路径跨层测试（`mail_slice`、`mail_matrix`）离线 PASS，真机未验证；带红点授权领取待自然样本 | 无红点大厅早退 `completed`、零点击、零越权（`run-1797861086663-02`）；2026-12-22 自然红点（9/100、未读 1）下未授权 `run-1797947729634-03`：`failed / action_failed` 于 `ReceiveMail`，`ClickSelf ok=false / dispatch_status=failed`、审计 `mail:claim decision=ask / policy_approval_required`、2 次导航点击后**零领奖点击**，`trace.jsonl==trace.query` 9 行；唯一未读为“制作组通讯#72期奖励发放”200 合成玉且 `ReceiveMail` 命中“收取所有邮件”，按不领高价值/活动歧义项与合成玉不变约束未签发 grant，单次人工授权领取仍待普通低价值邮件补验；2026-12-23 再验未授权 `run-1797960028632-01`：`failed / action_failed` 于 `ReceiveMail`、`dispatch_status=failed / policy_approval_required`、审计 `mail:claim decision=ask`、1 次导航点击后零领奖点击、`grants=0`，未对活动邮件签发 grant，见 [`acceptance/m2-mail-slice.md`](acceptance/m2-mail-slice.md) |
| 肉鸽（Roguelike）/ Copilot / SSS | 未实现 | — | 上游对应语义（`copilot/`、`roguelike/`、`stronghold_protocol/`）不解析、不执行 |
| `StartUp` 冷启动（`start_game_enabled=true`） | 未验证 | — | 需要模拟器侧启动 App 权限与冷启动路径 |
| 切换账号 / 多账号 | 未实现 | — | — |

任务矩阵与覆盖扫描：`docs/acceptance/m2-matrix.md`、`docs/acceptance/m2-coverage.md`、`docs/acceptance/startup-coverage.md`（后两者为生成文档，`--check` 保一致）；Mail B0 扫描归档见 [`acceptance/m2-mail-coverage.md`](acceptance/m2-mail-coverage.md)、B1 验收见 [`acceptance/m2-mail-slice.md`](acceptance/m2-mail-slice.md)；Fight 覆盖与 B6 固定 1-7 真机记录见 [`acceptance/m2-fight-coverage.md`](acceptance/m2-fight-coverage.md) / [`acceptance/m2-fight-slice.md`](acceptance/m2-fight-slice.md)，Recruit 单槽位切片真机记录见 [`acceptance/m2-recruit-slice.md`](acceptance/m2-recruit-slice.md)，Mall 信用商店切片真机记录见 [`acceptance/m2-mall-slice.md`](acceptance/m2-mall-slice.md)，Infrast 只读切片真机记录见 [`acceptance/m2-infrast-slice.md`](acceptance/m2-infrast-slice.md)。

**任务边界与计划前提（所有切片通用）**：

- `Award` 是低风险奖励领取（非消耗型）；`source=task_engine` 且 `task_type` 为 `StartUp` / `Award` 的 `input:tap` / `input:swipe` 保持 AutoAllow；`AwardInspect` 的结果不会触发或解锁 `Award`。
- `FightStart` / `RecruitStart` / `MallBuyCredit` / `MailClaim` 等消耗型任务必须 Ask；grant 绑定签发时的 lease/epoch 与预算，不能使用 `any` / `persistent`，换租约 / epoch / 重启 / kill switch 后立即失效。人类 CLI 单次 grant 驱动 `FightStart` 已真机验证；`maa-agent run` 已通过 ADR-008 实验路径于 2026-12-23 完成一次真机固定 1-7 单局（`run-1798023537233-12`，`completed / fight_completed`，理智 `201→195`；`fight:start` grant `grant-1798023525523471900-62` 绑定 AI lease/epoch 11、`count=1`、run_id 级预算、`used_count=1`、用后立即 revoke，有效 grant=0）。ADR-008 实验路径默认关闭（daemon `--allow-ai-consuming` + `maa-agent run --allow-ai-consuming`，默认 `false` 不变）：run 级预算与 Agent grant 预检已实现并离线测试，其余 AI 消耗任务（`Award`/`MailClaim`/`MallBuyCredit`/`RecruitStart`）、普通邮件、无稀有标签 `RecruitStart` 成功路径、自然弹窗样本、`Mall` 详情自然商品真机仍待验证/待办；详见 [`adr/ADR-008-ai-consuming-grant.md`](adr/ADR-008-ai-consuming-grant.md) §8。
- `InfrastInspect` / `RecruitInspect` / `MallInspect` / `AwardInspect` 已支持从已确认大厅自动只读导航：双锚点确认大厅（`TerminalDefault` + `InfrastDefault`）后仅通过对应 `*:inspect` 能力点击安全入口；`MallInspect` 额外点击已确认的 `信用交易所` 页签；`RecruitInspect` 经 `RecruitFlag` + 安全槽位进入标签页。目标页已在前台时零点击；点击后 800ms 等待 + 最多 10 次仅抓帧轮询（350ms/次）；总导航点击最多 3 次，不点击领取/购买/招募开始/刷新/加急/活动高价值入口，未知界面/低置信度/危险弹窗 fail-closed。计划仍以 `StartUp` 回大厅为前提；`SanityInspect` 仍要求 1-7 详情页或大厅；`FightInspect` / `RecruitStart` 等其余切片保持原前置界面。离线 `crates/maa-ipc/tests/inspect_nav.rs` 9 tests PASS。

## 3. 控制与恢复

| 能力 | 状态 | 验证级别 | 说明 |
| --- | --- | --- | --- |
| 暂停 / 恢复 / 停止 | 已实现 | **真机 PASS** | 语义符合计划 §0.1-B；含停止屏障 |
| 单写者租约（`epoch`） | 已实现 | **真机 PASS** | `epoch` 递增；`command_id` 幂等重试；旧 epoch 证明被拒（`stale_or_missing_lease`，`pending_after_old_proof=0`） |
| 人类 / AI 租约隔离 | 已实现 | **真机 PASS** | AI 不能接管人类租约；AI 权限不随运行时提权 |
| GUI 关闭后任务继续 | 已实现 | **真机 PASS** | daemon 承载任务，GUI 只是客户端 |
| 重开 GUI 接回租约 | 已实现 | **真机 PASS** | 同 owner 接回既有租约，不新起运行 |
| ADB 断线重连 | 已实现 | **真机 PASS** | 断连 → `state=error` + GUI 横幅；重连 → `state=connected` |
| 会话持久化与重启降级 | 已实现 | **真机 PASS** | `session.json`（`maa-rs/session/1`）标记 running/pid；重启后旧租约拒绝、新会话重新获取 |
| kill switch | 已实现 | **真机 PASS** | 无需租约、幂等（`already_engaged`）；撤销 AI 租约并阻断 AI 写入；CLI 与 GUI 均可触发 |
| Policy / Capability（`deny`/`ask`/`auto_allow`/`auto_deny`） | 已实现 | **真机 PASS** | 离线 8 例 policy 测试通过；P0-SEC Win11 真机验证人类 lease 拒 AI 直写、CoopGrant 短 TTL 消费/撤销、硬红线、预算、审计脱敏与 `policy_version` 递增（见 [`acceptance/p0-write-consistency.md`](acceptance/p0-write-consistency.md)）；2026-12-22 人类 CLI 单次 `fight:start` grant 真机验证（`run-1797933103665-03`，`subject=cli`、`time_window`、`used_count=4/16`，用后立即 `policy.revoke`、有效 grant=0）；2026-12-23 ADR-008 实验路径 AI lease epoch 11 单次 `fight:start` grant 真机验证 `run-1798023537233-12`（run_id 级预算 `count=1`、多点击只扣 1、`used_count=1`、用后立即 revoke、active=0，理智 `201→195`）。`Award` 低风险奖励领取的 `input:tap/swipe` 保持 AutoAllow；消耗型任务必须 Ask 且绑定 lease/epoch |
| CoopGrant（短 TTL 单次安全空白区） | 已实现 | **真机 PASS** | 真实下发且真实鼠标不动 |
| 无人值守自动化（ADB 自愈 / 通知 / 本地定时 / Webhook） | 已实现 | **离线 PASS（待自然真机复验）** | 默认全部关闭；v0.2.0 支持本地/UTC 时区定时调度、`StartUp` / `Award` / `InfrastCollect` / `InfrastShift` 白名单与最小权限有界 `infrast:collect` grant（切换回非基建任务自动撤销）、下一班次倒计时、脱敏回环/私网 Webhook 战报与 `automation.test_webhook` RPC（需租约、`config:write`）；真机未验证 |

## 4. 协议与数据

| 能力 | 状态 | 验证级别 | 说明 |
| --- | --- | --- | --- |
| JSON-RPC 2.0（WS + stdio） | 已实现 | **真机 PASS** | 单连接多请求、通知、订阅补发（`seq > since_seq`） |
| `rpc.discover` 自描述 | 已实现 | **真机 PASS** | 方法表 + schema 引用，AI 无需读源码 |
| 15 个 JSON Schema | 已实现 | **离线 PASS** | 代码生成，`xtask schemas --check` 保同步 |
| 发现文件 + bearer token | 已实现 | **真机 PASS** | 回环绑定；401 语义已验证；`daemon.json` 不入库 |
| 退出码与降级语义 | 已实现 | **真机 PASS** | 2=校验失败，3=已运行，4=内部错误；`last_error.json` |
| `NodeTrace` + `trace.jsonl` | 已实现 | **真机 PASS** | 磁盘与 `trace.query` 一致；按 `run_id` 过滤；`trace.runs` 分页 |
| `observe.screenshot`（只读） | 已实现 | **真机 PASS** | 2s 限流（`observe_rate_limited`）；任务运行时由任务持有（`observe_capture_owned_by_task`） |
| 失败诊断 `trace.query.failure` | 已实现 | **离线 PASS** | 2 例；脱敏诊断包 `diagnosis.export` 不含像素与凭据 |
| loopback HTTP / SSE 传输 | 已实现 | **离线 PASS** | `crates/maa-ipc/src/http/`：`POST /rpc`、`GET /health`、`GET /events`（含回环 Host/Origin 校验、常量时间鉴权、限流、连接上限与 slowloris 超时防护）；`crates/maa-ipc/tests/http_sse.rs` 5 tests PASS |
| `infrast.preview_shift` / `automation.test_webhook` | 已实现 | **离线 PASS** | `infrast.preview_shift` 严格只读零点击预演（无需租约，可附带只读无人机读数）；`automation.test_webhook` 需租约与 `config:write`，仅允许脱敏回环/私网 HTTP |

## 5. MCP 网关

| 能力 | 状态 | 验证级别 | 说明 |
| --- | --- | --- | --- |
| 只读模式（原 12 工具） | 已实现 | **真机 PASS** | 写工具返回 `tool_not_enabled` |
| 只读 Agent 工具（`maa_agent_state` / `plan` / `diagnose`） | 已实现 | **离线 PASS + Win11 真机只读冒烟 PASS** | 只能调用 `trace.runs` / `trace.query`；不执行计划、不签发授权、不写文件；真实 stdio 冒烟 `tools/list` 15 个工具（3 个 `maa_agent_*` 均 `readOnlyHint=true`、`destructiveHint=false`，无 `maa_agent_run`），三工具调用成功、`plan.executed=false`，调用前后队列/租约/grant/Policy 无变化，见 [`mcp.md`](mcp.md) §5 |
| 受控写（两把钥匙） | 已实现 | **真机 PASS** | 单边开启被拒；`--allow-write` + `MAA_RS_AI_WRITE_KEY` 齐备才生效；缺密钥启动即 `ai_write_key_missing` |
| 直写（`--direct-write` + daemon `--direct-input`） | 已实现（权限闸门） | **真机 PASS**（闸门 / 参数校验） | 越界点被拒（`point_out_of_bounds`）；真实点击下发只覆盖 CoopGrant 安全空白区用例，未用于常规任务流程 |
| 消耗型任务（`FightStart` / `RecruitStart` / `MallBuyCredit` 及旧聚合名 `Fight` / `Recruit` / `Mall` / `Infrast` 等） | 默认拒绝 | **离线 / 真机 PASS** | 仅 `--allow-write` 且未显式给 `--allow-consuming` 时，`maa_task_append` 在网关前置拒绝（`consuming_action_disabled`），不入队；只读工具与 `maa_agent_*` 不受影响；daemon 侧 Ask、预算与 lease/epoch grant 绑定保持不变。`Award` 是低风险奖励领取（非消耗型），其 task_engine 输入保持 AutoAllow |
| kill switch（MCP 侧） | 已实现 | **真机 PASS** | engaged 后 AI 调用返回 `kill_switch_engaged` |
| 审计与参数卫生 | 已实现 | **离线 PASS** | 不写 token / 密钥；不打印发现文件内容 |
| HTTP / SSE 传输 | 未实现 | — | — |

## 6. 识别与视觉

| 能力 | 状态 | 验证级别 | 说明 |
| --- | --- | --- | --- |
| `MatchTemplate` | 已实现 | **离线 PASS + 真机** | OpenCV CCOEFF_NORMED；54 例对照 cv2 oracle；1280×720 基线 ROI 缩放 |
| `OcrDetect`（PP-OCRv6，det+rec） | 已实现 | **离线 PASS** | 95/95 = 100%（门槛 98%）；`text` 任一命中 / 子串匹配 |
| `JustReturn` | 已实现 | **真机 PASS** | — |
| 动作：`ClickSelf` / `ClickRect` / `DoNothing` / `Stop` / `Swipe` | 已实现 | **真机 PASS** | `highResolutionSwipeFix=true` 与 `specialParams` 额外值显式 `unsupported_feature` |
| `PaddleCharOCR` | 未实现 | — | 显式 unsupported |
| `resource/onnx/*.onnx` | 未实现 | — | 显式 unsupported |
| OCR / 视觉栈**冻结** | 策略 | — | 不新增算法、不改模型、不做调参；只修 bug |
| OCR 节点回放黄金样例 | 已固化 | **本机回归 PASS** | 真机 `StartUp` 帧 `testdata/ocr_replay_golden/startup_todays_supplies.png` + `manifest.json`（帧 SHA-256 `e9f69730…166d7`，ROI `[500,50,300,150]`，预期文本「今日配给」，真机分数 `0.9992564`）；`xtask ocr-golden` 与 workspace 测试校验资源/模型哈希与最低分 0.98；真实 `StartUp` 139 条 trace 在 `xtask replay --ocr` 下 `identical=true`、零分叉 |

## 7. Runtime Surface

| 能力 | 状态 | 验证级别 | 说明 |
| --- | --- | --- | --- |
| Surface 抽象（`RuntimeProvider` / `FrameSource` / `InputSink` / `Supervisor`） | 已实现（阶段 1） | **真机 PASS**（ADB） | 默认 provider 仍为 `adb`；`core.connect` 只新增可选 `provider` 与只读 `surface` 字段 |
| ADB + MuMu 内部迁入 | 已实现 | **真机 PASS** | 行为与迁移前一致 |
| Mock provider | 已实现 | **离线 PASS** | 云侧与测试用 |
| PC Window Surface | 已合入 `main` | **Win11 真机 PASS** | `pc_window` provider（`crates/maa-controller/src/pc_window.rs`、`crates/maa-controller/src/win32_backend/`）、`PrintWindow` 挂起防护 `b14a825`、`foreground_only` 焦点守卫；原 PoC 分支已归档为 tag `archive/pc-surface-poc`；Win11 `1269×713` 全栈验收 `0 P0 / 0 P1 / 0 P2`，`maa doctor --bench 5` `40.39 FPS` / `p50 24.67 ms` / `p95 25.16 ms`（[`acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md`](acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md)） |
| VideoSurface | 仅预留接口 | — | 无实现 |
| 多分辨率归一化 | 已实现 | **离线多分辨率 + PC `1269×713` 真机 PASS** | `ViewportTransform` / `FrameScale`；`crates/maa-vision/tests/multi_resolution.rs` 与 `crates/maa-task/tests/multi_resolution.rs` 覆盖 `1600×900` / `1920×1080` / `2560×1440` / `21:9` 黑边检测与模板缩放；真机已验 `1280×720` 与 PC `1269×713` |

## 8. 工程化与质量

| 能力 | 状态 | 验证级别 | 说明 |
| --- | --- | --- | --- |
| fmt / clippy（`-D warnings`）/ test | 已实现 | **本机 PASS** | `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` |
| GitHub Actions CI | 已实现并**实际执行** | **CI PASS** | **4 个 job**（`ci hygiene` / `linux` / `windows` / `desktop-windows`）通过；[`52112222539`](https://github.com/Yi41/maa-rs-community/actions/runs/52112222539)（`main` @ `2c6bdd2`）；历史 3-job 基线 [`51083196296`](https://github.com/Yi41/maa-rs-community/actions/runs/51083196296)（`main` @ `1fcd896`）；真机、GUI 交互、PC 窗口不纳入 hosted CI |
| `maa-agent`（MVP 框架） | 已实现 | **离线 PASS + 真机只读 PASS** | 离线测试、门禁与 CI 通过；ADR-008 消耗授权实验路径已实现默认关闭，2026-12-23 真机单次固定 1-7 `FightStart` PASS（`run-1798023537233-12`，理智 `201→195`，run_id 级 `fight:start` grant `used_count=1/1` 用后立即 revoke，active=0；此前唯一一次人工“开始并放弃”刷新代理指挥快照并核对理智全额返还 201/201，详见 ADR-008 §8）；Win11 真机只读：`SanityInspect`（1-7 详情页 `117/201`、大厅 `201/201`，零点击）、`AwardInspect`（日常有奖励 / 周常无奖励 / 大厅与过渡帧失败关闭 / 领取弹窗 `run-1797929382399-01` 失败关闭，均零点击）、`InfrastInspect` 通知字段（有通知 `true` / 无通知 `false`，零点击）、`MailInspect` 自然红点 `mail_present` 只读与未授权 `MailClaim` 在 `ReceiveMail` 被 Ask 拒绝（零领奖点击）、`InfrastInspect` / `RecruitInspect` / `MallInspect` / `AwardInspect` 大厅自动只读导航（4 个真机 run 均 PASS，仅 `*:inspect` 导航点击）、`state` / `plan --goal examples/agent/spend-sanity.json`、MCP `maa_agent_*` 真实 stdio 冒烟、`diagnose` 分类与对比、只读脱敏回归；`maa-agent run` 已在 ADR-008 实验路径对 `FightStart` 固定 1-7 单局真机验证 PASS（其余 `Award` / `MailClaim` / `MallBuyCredit` / `RecruitStart` 经 AI 执行未真机）；未捕获任务列表/按钮未加载完成的精确帧；未做低价值普通邮件单次授权领取；无稀有标签 `RecruitStart` 成功路径未验；自然弹窗样本待补；`Mall` 详情步骤已实现并离线测试 PASS（自然商品详情真机待验证）；消耗类 grant 在 Agent `ai` 租约下默认仍不放开；ADR-008 实验路径默认关闭（默认 `false` 不变），默认仍人类主导执行。见 [`agent.md`](agent.md) |
| `maa-agent diagnose`（trace 诊断） | 已实现 | **离线 PASS + 真机只读 PASS** | 证据不全返回 `unknown`；动作 accepted 未视觉确认 → 动作 `unknown` / `missing_evidence` 含 `action_unverified`，run 结论仍 `completed`，recovery 提示只读 `observe.screenshot` 或下一轮 `Inspect`；路径/密钥自由文本脱敏测试通过，`schema`（如 `maa-rs/trace-diagnosis/1`）与中文斜杠提示不被误伤；真机只读 `run-1797920831951-01` 归类 `unknown_surface` 并与 `run-1797920995636-07` 对比 `common_steps=0`，`run-1797920875660-03` 结论 `completed`、对比 `common_steps=2`；默认不写 `testdata`，`--sample-out` 的 `expected.schema` 保持完整；见 [`trace-diagnosis.md`](trace-diagnosis.md) |
| `diagnose` 失败分类与成功对比 | 已实现 | **离线 PASS + Win11 真机只读 PASS** | `failure_class`、`comparison`；真机失败 run 分类 `mode=unknown_surface` / `root_cause.category=popup_or_unknown_surface`，与最近成功 run 对比 `common_steps`；见 [`trace-diagnosis.md`](trace-diagnosis.md) |
| 离线回放 / 差分 / lint | 已实现 | **离线 PASS** | fixture 回放一致；`xtask replay` 输出 `maa-rs/replay-diff/1` 差分报告定位首个分叉；`--lint-only` 无告警 |
| 可复现构建 | 已实现 | **本机 PASS** | `hash-manifest --check`（24 文件 / 3 pins）；`release-check.ps1` 全流程通过 |
| GUI 桌面外壳（Tauri 2，PRTS 桌面端） | 已实现 | **Win11 只读 7/7 UIA 验收 PASS + v0.2.0 交互离线校验** | 日常主页 / 工程遥测调试台双视图、一键预检授权弹窗、只读实时帧追踪 + 光学目标锁定 HUD、自定义日常方案、**原生系统托盘与关闭最小化到托盘**（`57a8309`）、基建排班 JSON 导入 / 只读预演确认与本地定时倒计时（[`acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md`](acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md)） |
| 代码模块化（v0.2.0） | 已实现 | **本机门禁 PASS** | `crates/maa-controller/src/{adb,win32_backend}/`、`crates/maa-core/src/{policy,pc_tasks,task_runner}/`、`crates/maa-ipc/src/{server,http}/`、`crates/maa-task/src/{observe.rs,action.rs,infrast_shift_live/,slices/}` 与 `apps/desktop/src/` 已全面按职责拆分子模块；全部 Rust 生产文件（不含测试文件）与桌面端 JS / `daily-*.css` 均 `<1,500` 物理行（仅 `debug-ui.css` 为 1,415 非空行 / 1,633 物理行） |
| macOS 支持 | 未验证 | — | 未构建、未真机 |
| Windows 便携发行包 | 已实现（`v0.1.0` 已发布） | **CI 打包 + clean-PATH 冒烟 PASS** | `.github/workflows/release-windows.yml` 自动构建 `maa-rs-windows-x64.zip`（`maad.exe` / `maa.exe` / `maa-desktop.exe` / `LICENSE` / `NOTICE` / `resource.lock` / `start-maa-desktop.ps1` / `bootstrap-vendor.ps1`）+ `SHA256SUMS.txt` + clean-PATH 冒烟测试 + GitHub Release 自动附着；代码签名与自动更新未做 |

## 9. 平台与合规

| 项 | 状态 | 说明 |
| --- | --- | --- |
| 真机验证平台 | Win11 + MuMu 12（`1280×720`）与 Win11 + 《明日方舟》PC 原生客户端（`1269×713`，`foreground_only`） | 双真机环境，均已留存验收报告 |
| 客户端 / 资源版本 | 国服（CN）+ 官方快照 `bf524a2` | 其它 variant 未真机验证 |
| Linux | Mock / fixture + 离线验收 | `scripts/verify-m0-ipc.sh` 真实进程级验证通过 |
| 第三方清单 | `docs/compliance/THIRD_PARTY.md` | 许可证与来源已由维护者人工核对；风险项（模板图含游戏美术）保留在表内；**不构成法律结论** |
| 上游资源分发 | 不入库 | `vendor/` 由 `resource.lock` 固定并 gitignore |
| 仓库内测试资产 | `testdata/` 含少量模板截图与帧图 | 仅用于离线回归与模板匹配 oracle |

---

## 维护规则

1. 状态变化时**只改本页**，再由本页同步到根 `README.md` §4/§5 与 `docs/README.md` 的引用段落。
2. 「已验证」必须有 `docs/acceptance/*.md` 或 CI 运行记录支撑；没有证据的一律写「已实现未真机」或「未验证」。
3. 不写「1:1 复刻」「全功能覆盖」；不把 PoC 分支的成果写成 `main` 的能力。
4. 数字只在本页 §1 维护。

## M5 多局 Fight（feature/daily-mvp，仅离线实现）

- 新增独立默认关闭 `--allow-ai-multi-run`（daemon + `maa-agent run`），仅 `fight:start` 可签发受控 run-scoped `count=N`（2..=5；绑定当前 AI lease/epoch、`plan_id`、`stage=1-7`、`sanity_cost=6`、`sanity_floor`、短 TTL）；`mall:buy_credit`/`recruit:start`/`mail:claim` 仍只允许 count=1。
- 预算键为 `(grant_id, run_id)`：同 run 换 task_id/多次点击只扣 1，不同 run 各扣 1；Accepted/Unknown 扣 1（Unknown 立即停止不重试），明确零写入失败可 rollback，放弃返还理智不退款；旧 epoch/revoke/kill switch 立即失效。
- Planner/Validator：`SpendSanity.max_runs` 1..=5，每局独立 `run_id` 与战后 `SanityInspect` checkpoint，失败/超时/Unknown/理智不匹配/floor 立即停止，不碎石/吃药/换队/连续代理。
- 状态：**离线测试通过（policy/ipc/agent），真机多局与多局失败/Unknown 未验证**；此前单局 1-7 真机验证见 ADR-008 §8，不能外推为多局或全部消耗任务通用。

## M6 Daily Orchestrator（feature/daily-mvp，仅离线实现，真机未执行）

- **GoalSpec/Planner**：新增 `Objective::CollectInfrast`（`InfrastInspect` 保持只读，`CollectInfrast` 独立使用 `infrast:collect`）；`daily-mvp.json` 示例按 `EnsureLobby → ClaimTaskRewards → ClaimMail → CheckRecruit → CollectInfrast → CheckCreditStore → SpendSanity` 生成依赖 DAG。`StartUp` 为大厅锚点；每项任务首步显式依赖 lobby，单项跳过不破坏其他任务依赖；`FightStart` 每局仍带独立 `run_id`、战后 `SanityInspect` checkpoint 与 `floor + 6` gate。
- **Grant 草案**：`maa-agent plan` 输出 `objectives` 与按 capability 独立的 `grant_drafts`（独立 scope/TTL/风险/资源上限/`plan_id`；不生成通配或合并权限；多局 `fight:start` 标 `multi_run_confirmation_required` 并要求人类明确批准 N）；Agent 永不自行调用 `policy.grant`。
- **报告**：`maa-agent run` Report 增加 `objectives`、`grant_drafts`、`initial_state`、`final_state`、每步 `grant_id`、`lease_released`、`active_grants_after` 与 `revoke_status`（`no_active_grants` / `active_grants_remaining_human_revoke_required` / `not_applicable_no_granted_steps` / `unknown_policy_status_failed` 等）；跳过/暂停/失败均逐项记录理由，不把跳过算成功。`NodeTrace`/schema 必填字段与 JSON-RPC 方法未改。
- **离线验证**：`crates/maa-agent/tests/daily.rs`（DAG/顺序/CollectInfrast、独立 grant 草案、跳过与暂停审计报告、max_runs 边界）与既有 workspace 测试通过。**真机未执行**：本轮环境无 MuMu/ADB/隔离 daemon，M1–M6 单项与端到端日常链真机均未验证；自然普通/活动邮件、无稀有标签 `RecruitStart` 成功路径、9h 控件、自然商品详情、Infrast 各区域自然收取、多局失败/Unknown 真机仍待自然样本验证。历史真机记录（ADR-008 §8、`m2-*`）仅适用于旧基线，不构成本轮验收。

## M7 Daily Tasks MVP 安全闭环（fix/daily-mvp-safety-closure，仅离线实现与跨层测试）

审计基线 `1bc52233e8efdfd7026a8fb515d33f15b8b125dd`；本轮只修复审计发现的安全边界缺口，不新增业务模块、不改 RPC 方法、`rpc.discover`、`NodeTrace`/核心 schema 必选字段、OCR/视觉栈、1280×720 基准或冻结范围。设计见 [`adr/ADR-009-daily-safety-closure.md`](adr/ADR-009-daily-safety-closure.md)，测试矩阵见 [`acceptance/daily-safety-closure.md`](acceptance/daily-safety-closure.md)。

| 能力 | 状态 |
| --- | --- |
| Mall Policy 实际价格接线 | **离线跨层验证 PASS（真机未验证）**：已验证商品详情 OCR/模板价格 → task 内部 `WriteAuthorization::MallCreditPurchase { product, price }` → `RecordingSurface` 校验白名单/整数价格 1..=50 → `PolicyRequest.cost_units=price` → Policy 预算预留；调用方零成本/缺价格/非法价格均被拒绝。 |
| Mall 每日预算 | **离线跨层验证 PASS（真机未验证）**：committed + pending + 本次 ≤100（单件 ≤50），`command_id` 幂等、`(grant_id/run)` 不受重复点击重复扣；Accepted 提交、Unknown 保守提交且不重试、明确零写入失败才 rollback；`policy.json` 持久化每日账本，daemon/Agent 重启保持；日切口径沿用 Policy 既有 UTC 日键。 |
| Fight daemon plan binding | **离线跨层验证 PASS（真机未验证）**：人类 grant 保存 `plan_id`/`plan_hash`/`stage=1-7`/`sanity_cost=6`/`sanity_floor`/`max_runs`/`count`；最终设备写入前 daemon Policy 逐项核对不可信任务参数与 grant 记录、AI lease/epoch、多局开关与 `1<=N<=5`；缺失/篡改/不匹配拒绝。 |
| Fight sanity floor 强制 | **离线跨层验证 PASS（真机未验证）**：每局 `FightStart` 必须引用 daemon 在 `SanityInspect` 完成时记录的新鲜 checkpoint（TTL 120s，绑定 plan/hash/lease/epoch/run，不可复用），且 `current >= floor + 6` 并等于开战前新鲜 OCR 读数；每局独立 `run_id` 计费一次，同 run 换 `task_id`/多次点击不重复扣，Unknown 后立即停止，Accepted 后游戏内放弃返还不退款。 |
| Mail OCR None fail-closed | **真实任务路径跨层测试 PASS（真机未验证）**：`ctx.ocr=None`、初始化/执行失败、超时、空结果、部分识别、未知/歧义奖励、源石/合成玉/加急、删除/忽略均在 `MailClaim` 动作前拒绝（`blocked` trace、零点击、无 `mail:claim` 审计/设备写）；已移除生产路径旧合成夹具 fallback。 |
| Recruit 9 小时 | **仅有离线 vendor ROI OCR 门禁（真机 9h 样本未验证）**：`RecruitStart` 在任何 `recruit:start` 设备写前必须由真实 `RecruitTimerH`/`RecruitTimerM` vendor ROI 严格 OCR 得到恰好 `09`/`00`；无法确认、缺失、OCR 失败、多行、非 9h 均零写，仅证据通过后进入人类授权流程；`recruit_time_verified` 为 `RecordingSurface` 内部 proof，AI 无 proof 被 Policy 拒绝；`RecruitInspect` 只读不受影响。 |
| 真机单项验证 | **未执行**（本轮环境无 ADB/MuMu 实例，未安装驱动、未伪造设备/截图/trace、未创建真实消耗 grant、未购买/招募/领取/开战）。 |
| 真机端到端 | **未执行**。 |
| 外部审计 | **待进行**；审计通过前不合 main，不宣称正式稳定版。 |

## M8 Policy 最终防御加固（fix/daily-mvp-policy-hardening，仅离线实现与跨层测试）

审计/起始基线 `32a14fb2db738d605029bfaf06ac3c7f43df088e`（`fix/daily-mvp-safety-closure` 保持只读）；本轮不新增业务模块、不改 RPC/schema 必选字段、OCR/视觉栈、1280×720 基准或默认开关。设计见 [`adr/ADR-010-policy-hardening.md`](adr/ADR-010-policy-hardening.md)，测试矩阵见 [`acceptance/daily-safety-closure.md`](acceptance/daily-safety-closure.md) §6。

| 能力 | 状态 |
| --- | --- |
| Mall 同一购买 run 最多一次有效购买 | **离线跨层验证 PASS（真机未验证）**：Policy 维护持久化 run 状态机（`reserved`/`committed`/`unknown_committed`/`rolled_back`，按可信 `grant_id:run_id` 索引）；同一 run 换 `command_id` 或 `task_id` 第二次购买被拒绝（`mall_run_purchase_pending` / `mall_run_already_purchased`），零设备写；同 `command_id` 幂等，不重复扣账/不重复点击。 |
| Mall 每日账本与并发 | **离线跨层验证 PASS（真机未验证）**：单件 1..=50、每日 `committed + pending + 本次 <= 100`；不同 run 独立计费，全部 Accepted/Unknown 购买都累计；两个不同 run 并发不超 100，同 run 两个并发 `command_id` 只有一个预留成功；`cost_units=0` fail-closed。 |
| Mall rollback / 重启 | **离线跨层验证 PASS（真机未验证）**：仅明确零写入失败允许 rollback 清除 pending 并释放 run 占用，旧 `command_id` 永久不可重放，重试必须使用新 `command_id` 重新经过完整详情验证/Policy；`reserved`（pending）、`committed`、`unknown_committed` 与已消费金额在 daemon 重启后保持；`policy.json` 损坏/不可解析时 Mall 消费 fail-closed（`mall_state_untrusted`），不当作新的一天。 |
| Fight 同一 `grant_id + run_id` 最多一次 `phase=start` | **离线跨层验证 PASS（真机未验证）**：Policy 持久化 fight start run 状态机（`reserved`/`committed`/`unknown_committed`/`rolled_back`，按可信 `grant_id:run_id` 索引并保存历史 `command_id`）；同一 run 第二次 `phase=start`（同或不同 `command_id`/`task_id`/新鲜 checkpoint）被拒绝（`fight_run_already_started` / `fight_command_id_duplicate`），零设备点击。 |
| Fight prepare 与预算 | **离线跨层验证 PASS（真机未验证）**：`phase=prepare` 在授权范围内始终允许，不扣 run 预算、不占 start 槽、不领取 checkpoint；每局一次 `phase=start` 扣 1；`count=1` 第二 run 拒绝，`count=N` 不同 run 各扣 1；Accepted 后放弃返还理智不恢复 start 槽、不退款。 |
| Fight Unknown / rollback / 重启 | **离线跨层验证 PASS（真机未验证）**：Unknown 保守标记 `unknown_committed`、消耗本局 1 并永久禁止该 run 再次 `phase=start`；明确零写入失败 rollback 后才释放 reservation，旧 checkpoint 保持已领取不可复用/不可用同 id 重录重新激活，重试必须重新 `SanityInspect` 获取新 checkpoint；`reserved`/`committed`/`unknown_committed` 状态跨 daemon 重启保持；`policy.json` 损坏时 AI fight start fail-closed（`fight_state_untrusted`）。 |
| 既有安全机制 | **保持**：默认 `--allow-ai-consuming=false`、`--allow-ai-multi-run=false`；`GrantLeaseBinding`、lease/epoch、command_id 幂等、stop barrier、kill switch、人类 active lease 优先、未知界面 fail-closed、Mall 每日 100/单件 50、Fight 固定 1-7 每局理智 6、sanity floor、每局独立 run 与 `SanityInspect` checkpoint 均未弱化；revoke/epoch 改变/kill switch/人类 active lease 均立即拒绝且零点击。 |
| 真机与审计 | **本轮未执行真机**（未安装驱动/改系统/伪造 ADB/创建真实消耗 grant/执行 Mall 购买、RecruitStart、MailClaim、FightStart）；Recruit 真实游戏 9h OCR 样本仍待验证；Daily Tasks 端到端仍待验证；所有离线测试不得写成真机通过。等待下一轮独立审计，审计通过前不合 main。 |
