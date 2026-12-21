# M2 B4 Mall（信用商店）最小切片验收记录

- 当前状态：离线实现 + 离线/回放测试 + 全量离线门禁 PASS；待真机只读/单次购买验收。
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

- `MallInspect`：空参数 `{}`；默认 `AutoAllow`，内置预算 `64/run`，每次抓帧按单次计数；仅观察 `CreditStoreOcr` + `CreditShop-CreditOcr` 及商品/购买按钮/售罄/信用不足状态，零点击、零购买。
- `MallBuyCredit`：空参数 `{}`；默认 `Ask`，仅 `human` / `gui` / `cli` 可显式授权，AI/automation 自授拒绝；沿用 `mall:buy_credit` 单次计数与 session/run 预算。
- 写路径仅点击 `CreditShop-BuyIt` 一次，授权一次即消耗 1 单位；点击后在 12s 上限内以 500ms 节流等待 `CreditShop-Bought`（无状态变化不刷 trace），不自动点击收起弹窗；任何危险弹窗、`CreditShop-NoMoney`、售罄、未知页面或超时都 fail-closed 且零重试。
- 策略层 `is_hard_redline_request` 增加 `voucher` / `certificate` / `paid` / `refresh` 标记并允许 `MallInspect` / `MallBuyCredit` 任务类型白名单；`mall:buy_credit` 带 `originium` / `orundum` / `voucher` / `certificate` / `paid` / `refresh` / `expedite` / `stone` / `sanity` / `medicine` 时即使有 grant 也硬红线拒绝。

## 3. 离线压测与回放结果

- `crates/maa-ipc/tests/mall_slice.rs`（4 tests PASS）：
  - 非信用/付费硬红线拦截：grant 存在下 popup（`RecruitRefreshConfirm`）、信用不足（`CreditShop-NoMoney`）、非信用页面（`UnknownSurface`）均零点击、grant `used_count=0`；`originium/orundum/voucher/certificate/paid/refresh/expedite/stone/sanity/medicine` 全部硬红线拒绝；`MallInspect` 单次预算审计 `used_count=0/remaining=63`。
  - `UseStone` / `GachaConfirm` 弹窗 fail-closed + 脱敏诊断包无 token/`write_key`/像素泄漏。
  - 未授权 `MallBuyCredit` Ask 拒绝 `permission_or_policy` 零点击；人工授权 `budget.count=1` 后单次购买 `mall_purchased`，仅 1 次 `CreditShop-BuyIt` accepted 点击，`CreditShop-Bought` 只读终止，grant `used_count=1`，立即 `policy.revoke`。
  - 购买途中 `task.stop`：`action_result=unknown`、`in_flight_unknown=1`、trace `dispatch_status=unknown`、`trace.jsonl` 与 `trace.query` 逐行一致。
- `crates/maa-replay/tests/mall_matrix.rs`（1 test PASS）：录制的 `CreditShop-BuyIt` Unknown 回放为 Unknown，`unknown_actions=1`、零合成点击、diff identical。
- 全量离线门禁：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --locked --no-fail-fast`、`cargo run -p xtask -- schemas --check` 全部 PASS。