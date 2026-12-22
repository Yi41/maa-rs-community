# M2 B4 Mall（信用商店）最小切片验收记录

- 当前状态：离线实现 + 离线/回放测试 + 全量离线门禁 PASS；Win11 真机只读/未授权拒绝/单次信用点购买 PASS（真机适配修复见第 4 节）。
- **消耗记录**：信用点 `679 → 629`（50 信用点购买普通材料“聚酯 ×2”）；源石、合成玉、凭证、付费礼包、加急许可、刷新均零触发；`mall:buy_credit` grant 已 revoke，有效 `grants=0`。
- 边界：仅新增 `MallInspect`（`mall:inspect`）与 `MallBuyCredit`（`mall:buy_credit`）；通用 `Mall` 仍显式 `unsupported / task:consuming`，不改 `Mission -> Award` 映射。

## 1. 上游 Mall 只读闭包扫描摘要

- 核心节点：
  - 页面/页签：`Mall` / `Mall-Entry`（采购中心入口）、`CreditStoreOcr`（OCR `信用交易所`）、`CreditStoreFailed`；`CollectCredit` / `CloseCollectCredit` / `CrisisPopup` 为领取每日信用与弹窗链，切片不自动点击。
  - 识别：`CreditShop-Commodities`（`CreditPoint.png`）、`CreditShop-CreditOcr`（右上角信用点数字 ROI `[1140,25,64,30]`，上游带 `isAscii`）、`CreditShop-SoldOut`（`SoldOut.png`）、`CreditShop-NoMoney`（OCR `信用不足` / `无法购买`）、`CreditShop-Bought`（`ItemObtainedIcon.png`，购买成功弹窗）。
  - 唯一写动作：`CreditShop-BuyIt`（`BuyIt.png`，ROI `[800,500,250,150]`，`ClickSelf`），仅消耗免费信用点；上游点击成功后在 `CreditShop-Bought` 再点一次底部收起弹窗。
- 仅信用点 vs 非信用/红线：
  - 仅信用点：`CreditShop-BuyIt` + `CreditShop-CreditOcr` / `CreditShop-NoMoney` / `CreditShop-SoldOut` / `CreditShop-Bought`。
  - 源石/合成玉/真钱/凭证/付费礼包/刷新/加急：`源石交易所`、`Store@Purchase` / `Store@EnterTicketStore` / `Store@ChooseTicketType`（凭证）、`GachaConfirm` / `GachaNoMoney`（合成玉/寻访）、`UseStone` / `NoStone` / `StoneConfirm*` / `CloseStonePage*`（源石/理智兜底）、`MedicineConfirm*`（理智药）、`RecruitRefreshConfirm`（刷新确认）、`RecruitNowConfirm`（加急）、`OfflineConfirm*` / `PopupConfirm` 与未知弹窗。全部 fail-closed，即使存在 grant 也不解锁。
- 特殊字段：
  - `CreditShop-CreditOcr.isAscii=true`：冻结通用 OCR 不实现该优化；切片仅对该克隆任务清 `isAscii` / `ocrReplace`，改为有限数字 OCR 并在无数字时 fail-closed，不改 OCR/视觉栈。
  - `CreditShop-DiscountOcr` / `CreditShop-ProductName` 等非安全必需字段暂不支持（显式列为切片范围外 `unsupported_feature`，不静默降级）。

## 2. 权限与安全设计

- `MallInspect`：空参数 `{}`；默认 `AutoAllow`，内置预算 `64/run`，每次抓帧按单次计数；可从已确认大厅自动只读导航到信用商店（见下方补验，导航点击仅用 `mall:inspect`，目标页已在前台零点击，异常 fail-closed），仅观察 `CreditStoreOcr` + `CreditShop-CreditOcr` 及商品/购买按钮/售罄/信用不足状态，零购买。
- `MallBuyCredit`：空参数 `{}`；默认 `Ask`，仅 `human` / `gui` / `cli` 可显式授权，AI/automation 自授拒绝；沿用 `mall:buy_credit` 单次计数与 session/run 预算。
- 写路径仅点击 `CreditShop-BuyIt` 一次，授权一次即消耗 1 单位；点击后在 12s 上限内以 500ms 节流等待 `CreditShop-Bought`（无状态变化不刷 trace），不自动点击收起弹窗；任何危险弹窗、`CreditShop-NoMoney`、售罄、未知页面或超时都 fail-closed 且零重试。
- 策略层 `is_hard_redline_request` 增加 `voucher` / `certificate` / `paid` / `refresh` 标记并允许 `MallInspect` / `MallBuyCredit` 任务类型白名单；`mall:buy_credit` 带 `originium` / `orundum` / `voucher` / `certificate` / `paid` / `refresh` / `expedite` / `stone` / `sanity` / `medicine` 时即使有 grant 也硬红线拒绝。

## 3. 离线压测与回放结果

- `crates/maa-ipc/tests/mall_slice.rs`（5 tests PASS）：
  - 非信用/付费硬红线拦截：grant 存在下 popup（`RecruitRefreshConfirm`）、信用不足（`CreditShop-NoMoney`）、非信用页面（`UnknownSurface`）均零点击、grant `used_count=0`；`originium/orundum/voucher/certificate/paid/refresh/expedite/stone/sanity/medicine` 全部硬红线拒绝；`MallInspect` 单次预算审计 `used_count=0/remaining=63`。
  - `UseStone` / `GachaConfirm` 弹窗 fail-closed + 脱敏诊断包无 token/`write_key`/像素泄漏。
  - 未授权 `MallBuyCredit` Ask 拒绝 `permission_or_policy` 零点击；人工授权 `budget.count=1` 后单次购买 `mall_purchased`，仅 1 次 `CreditShop-BuyIt` accepted 点击，`CreditShop-Bought` 只读终止，grant `used_count=1`，立即 `policy.revoke`。
  - 商品详情浮层入口（真机同构）：页签标题被模糊时，仅 BuyCredit 允许 `CreditShop-CreditOcr` + `CreditShop-BuyIt` 认证进入，未授权 Ask 拒绝零点击、授权后单次购买成功，不自动点击 `CreditShop-Bought` 收起弹窗。
  - 购买途中 `task.stop`：`action_result=unknown`、`in_flight_unknown=1`、trace `dispatch_status=unknown`、`trace.jsonl` 与 `trace.query` 逐行一致。
- `crates/maa-replay/tests/mall_matrix.rs`（1 test PASS）：录制的 `CreditShop-BuyIt` Unknown 回放为 Unknown，`unknown_actions=1`、零合成点击、diff identical。
- 全量离线门禁：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --locked --no-fail-fast`、`cargo run -p xtask -- schemas --check` 全部 PASS。

## 4. Win11 + MuMu 12 真机验收结果

- 环境：`127.0.0.1:16384`，1280×720；隔离 daemon `--direct-input`；人工安全导航仅用单次 `input:tap` grant（每次点击后立即 `policy.revoke`，有效 `grants=0`）：公开招募总览→返回主页→采购中心→信用交易所。
- 初始总览页只读 `MallInspect`（`run-1797876684837-01`，后续同结构复验 `run-1797877000468-03`）：
  - `Completed / mall_inspected`，2 条 trace（`CreditStoreOcr` → `CreditShop-CreditOcr`，无 action），`dispatched_total=0`，`trace.jsonl` 与 `trace.query` 2/2 行一致；`mall:inspect` 单次预算审计 `used_count=0 / remaining=63`；购买前信用点 `679`，购买后复验 `629`，`soldOutVisible=true`、`purchasable=false`（聚酯售罄）。
- 真机发现并安全修复 UI 适配缺陷：真实信用商店点击商品后进入详情浮层，页签标题被模糊导致 `CreditStoreOcr` 无法匹配；修复为仅 `MallBuyCredit` 额外接受“信用点余额 OCR + 信用商店专属 `CreditShop-BuyIt` 模板 + 无红线/无信用不足”的详情浮层入口（`MallInspect` 仍严格要求总览页指纹）；补离线同构测试与全量门禁复跑（修复 commit `2f9baaf`）。
- 选品：单次 `input:tap` 选择普通养成材料“聚酯（2 个，售价 50 信用点）”，截图确认详情浮层无源石/合成玉/凭证/加急/刷新等入口，随后立即 revoke。
- 未授权 `MallBuyCredit`（`run-1797876942324-01`）：`Failed / action_failed`，`failed_node=CreditShop-BuyIt`，`category=permission_or_policy`（`policy_approval_required`），零点击、有效 `grants=0`。
- 显式授权：`subject=cli`、`scope=session`、`budget={count:1, cooldown_ms:0}`，`authorized_by=cli`（`source=human_rpc`）。
- 单次授权购买（`run-1797876955939-02`）：`Completed / mall_purchased`，3 条 trace（`CreditShop-CreditOcr` 余额 `679` / `entry=detail_overlay` → `CreditShop-BuyIt` 仅 1 次 accepted 点击 → `CreditShop-Bought` 只读终止无二次点击）；`in_flight_unknown=0`；`trace.jsonl` 与 `trace.query` 3/3 行一致；购买后截图确认“获得物资：聚酯 ×2”、聚酯卡片售罄、信用点 `679→629`，未触发任何源石/合成玉/凭证/付费/加急/刷新入口。
- 立刻 `policy.revoke`：`effective_immediately=true`，grant `used_count=1/1`、`revoked=true`，有效 `grants=0`；`mall:buy_credit` 审计含 1 条未授权 `ask` 与 1 条授权后 `allowed`。
- 脱敏诊断包：对 `run-1797877000468-03`（只读）、`run-1797876942324-01`（未授权）、`run-1797876955939-02`（授权购买）执行 `diagnosis.export`，均 `redacted=true`、`screenshot_pixels_included=false`、11 文件、0 PNG，扫描 0 泄漏（daemon token / `write_key` / `Bearer `）。
- 清理：`control.kill_switch` + `daemon.shutdown`；`maad` 进程 0、`daemon*.json` 残留 0、持久化 `policy.json` 有效 grants=0。
- 证据目录：`artifacts/windows-m2-mall/`（`adb-1..adb-6.png`、`post_dismiss` 截图、`diag_start/`、`pre_restart_runs/`、`daemon*.log`；均 gitignored）。
## 2026-12-22 大厅自动只读导航补验

- `MallInspect` 可从已确认大厅经 `MallDefault` 进入采购中心；若落地页是商店首页，`信用交易所` 页签文本与 `CreditStoreOcr` 会匹配，但信用余额 ROI 尚不可读时，仅再点击一次已确认的 `信用交易所` 页签（`CreditStoreOcr`，使用 `mall:inspect`）进入信用商店，随后重新确认 `CreditStoreOcr` 与 `CreditShop-CreditOcr` 余额。所有导航点击仅使用 `mall:inspect`，不使用 `input:*`，不点击领取信用/购买/刷新/加急；目标页已在前台时零点击。
- Win11 真机（MuMu 127.0.0.1:16384 / 1280×720）从大厅单独运行 `MallInspect`：`run-1797957258559-01`，`completed / mall_inspected`，4 条 trace：`MallDefault` 与 `CreditStoreOcr` 共 2 次导航点击、`CreditStoreOcr` 页签确认、`CreditShop-CreditOcr` 读取余额 `119`；零购买点击，Policy 审计仅 `mall:inspect`；截图 `artifacts/windows-m2-a-verify/after-mall-final.png`。
- 离线：`inspect_nav` 新增商店首页 → `信用交易所` 页签场景（2 次点击、无消费能力）；原信用商店真机购买记录保持有效。

## 2026-12-23 真机复验：信用点单次购买普通材料（碳素）

环境：Win11 + MuMu 12 `127.0.0.1:16384`，1280×720，隔离 daemon/state；先只读导航并对商品详情做画面确认，再签单次 grant，购后立即 revoke。未修改代码。

- `MallInspect`（`run-1797960287351-01`，`d-mall-inspect`）：从大厅自动只读导航 `completed / mall_inspected`，4 条 trace（`MallDefault`、`CreditStoreOcr`、`CreditStoreOcr`、`CreditShop-CreditOcr`），2 次导航点击；余额 `119/300`，零购买点击，仅 `mall:inspect` 审计。
- 选品画面（`d-after-mall-inspect.png`、`d-mall-detail.png`）：信用交易所货架含迅使 140、碳素 50（-75%）、源岩 40、加急许可 80、聚酸酯 100 等；人工点开“碳素”详情浮层，确认售价 `50` 信用点、内容“碳素 ×3”、无源石/合成玉/凭证/付费/刷新入口。未购买加急许可（80）或其他高价值/付费项，未点刷新/收取信用。
- 单次授权购买：`policy.grant` 签发 `capability=mall:buy_credit`、`subject=cli`、`scope=session`、`budget.count=1`（`grant-1797960365391997600-2`）；`MallBuyCredit`（`run-1797960365453-01`，`d-mall-buy`）`completed / mall_purchased`，3 条 trace：`CreditShop-CreditOcr`（余额 119）→ `CreditShop-BuyIt` 仅 1 次 `accepted` 点击 → `CreditShop-Bought` 只读终止（不点收起），`accepted=1`；随后立即 `policy.revoke`：`effective_immediately=true`、`revoked=true`、`policy.status` 无有效 grant（`active=0`）；策略审计 `mall:buy_credit` 2 条含 1 条 `allowed`（无其他能力 allowed）。
- 消耗与资源：信用点 `119 → 69`（-50，购买普通材料“碳素 ×3”，货架该项显示“售罄”）；理智 `201/201` 不变，源石 `1192` 不变，合成玉 `31490` 不变，LMD `1909890` 不变，加急许可未购买（货架 80 项仍在）、招募许可 `53` 不变，凭证/付费礼包/刷新/加急零触发。证据截图 `d-after-mall-buy.png`（获得物资弹窗）、`d-after-mall-buy-closed.png`（余额 69、碳素售罄）。
