# M2 B5 Infrast（基建）最小切片验收记录

- 当前状态：仅 `InfrastInspect`（`infrast:inspect`）只读切片离线实现 + 离线/回放测试 + 全量离线门禁 PASS，Win11 真机只读验收 PASS（含通知图标字段：有通知 `run-1797921085626-08` `notificationVisible=true`、`notificationScore=0.95389`、零点击；无通知 `run-1797930301012-03` `completed / infrast_inspected`、`notificationVisible=false`、`notificationScore=0.19839`、1 条 trace `action=null`、零点击，未误报；`maa-agent state` 中 `infrast.notification_visible` 为 observed 且随最新 run 变为 false）；**`InfrastShift`（`infrast:shift`）与通用 `Infrast` 未实现**。
- 边界补充：`InfrastInspect` 可从已确认大厅自动只读导航到基建概览（见下方 2026-12-22 补验；目标页已在前台零点击，异常 fail-closed），计划仍以 `StartUp` 回大厅为前提；通知字段只表示是否看到右上角通知图标，不代表有可收物品。
- **消耗记录**：零资源消耗、零基建写操作（仅只读识别；导航两次单点均已 revoke，未点击红点/通知/收获/换班/进驻总览）。
- 边界：仅新增 `InfrastInspect`；通用 `Infrast` 仍显式 `unsupported / task:consuming`，不改变 `Mission -> Award` 映射；不改 OCR/视觉栈、既有 JSON-RPC/schema 必选字段、CI/LICENSE/NOTICE。

## 1. 上游 Infrast 只读闭包扫描摘要

- 入口/页面指纹：`InfrastBegin` -> `InfrastEnteredFlag`（`InfrastOverview.png`，ROI `[0,100,300,150]`，阈值 0.95）；`InfrastNotification` / `InfrastReward` / `InfrastExitReward` 为一键收获/通知链，切片不点击。
- 房间识别：`InfrastControl` / `InfrastControlMini`、`InfrastDorm` / `InfrastDormMini`、`InfrastOffice` / `InfrastOfficeMini`、`InfrastReception` / `InfrastReceptionMini`、`InfrastProcessing` / `InfrastProcessingMini`、`InfrastTraining` / `InfrastTrainingMini`、`InfrastRecycle` / `InfrastRecycleMini` 可直接复用冻结模板匹配（含 `maskRange`）；制造站/贸易站/发电站在上游使用 `RGBCount` + `nmsDistance` 多目标纯色竖条检测，当前单目标模板引擎不等价支持，切片显式标记 `productionRooms="unsupported_feature"`，不猜测数量。
- 干员/状态与换班链：`InfrastStationedInfo`、`InfrastEnterOperList`、`InfrastOperFace`、`InfrastOperNameOcr`、`InfrastOperSelected`、`InfrastOperListTab*`、`InfrastConfirmButton` 等依赖进房、干员列表筛选/滑动与入住确认；当前没有在真机确认稳定节点集与零误操作路径，按队列“仅在节点稳定且无风险时再实现”暂缓 `InfrastShift`，不暴露 `infrast:shift` 能力，避免误撤/误派干员。`custom_infrast` 明确不支持，输出 `customInfrast="unsupported_feature"`。
- 红线：`OfflineConfirm`、`PrtsErrorConfirm`、`UseStone`、`NoStone`、`MedicineConfirm`、`GachaConfirm`、`RecruitNowConfirm`、`RecruitRefreshConfirm` 与未知页面全部 fail-closed（零点击、零换班）。

## 2. 权限与安全设计

- `InfrastInspect`：空参数 `{}`；默认 `AutoAllow`，内置预算 `64/run`，每次抓帧按单次计数（`used_count=0 / remaining=63` 审计语义）；只读识别概览指纹与房间模板，输出 `rooms` / `roomsDetected`，不进入房间、不点换班、不领取收获。
- 输出显式 scope：`operators="unsupported_feature"`、`operatorDetailsReadable=false`、`roomShift="unsupported_feature"`、`customInfrast="unsupported_feature"`、`productionRooms="unsupported_feature"`、`multiInstanceDetection="unsupported_feature"`、`zeroClickPolicy="read_only_zero_clicks"`。
- 遇到任何危险弹窗、未知页面或模板/资源不完整时 fail-closed，零点击、零重试；即使存在 `infrast:inspect` grant 也不产生 `input:tap` / `input:swipe` / `infrast:shift` 请求。
- `InfrastShift` / 通用 `Infrast` 在 `task.append` 均显式拒绝 `unsupported_capability`；`task_capability("Infrast") == "task:consuming"`。

## 3. 离线压测与回放结果

- `crates/maa-ipc/tests/infrast_slice.rs`（2 tests PASS）：
  - catalog/权限/单次预算：`InfrastInspect` implemented、`infrast:inspect=auto_allow`、空参数、非空参数拒绝；通用 `Infrast` 与 `InfrastShift` 拒绝；概览帧 `Completed / infrast_inspected`，1 条 `InfrastEnteredFlag` trace、`action=null`、零点击、`infrast:inspect` 审计 `used_count=0 / remaining=63`、`trace.jsonl` 与 `trace.query` 行一致。
  - 异常 fail-closed：`UseStone` / `PrtsErrorConfirm` 弹窗与未知页面均零点击失败；grant 存在时也不产生写请求；`originium/stone/sanity/medicine/expedite/paid` 资源标记硬红线拒绝；脱敏诊断包无 token/`write_key`/PNG 像素，trace 行一致；3 次被阻断抓帧按单次计数消耗 grant `used_count=3`。
- `crates/maa-replay/tests/infrast_matrix.rs`（1 test PASS）：录制只读 `InfrastInspect` 回放 `Completed / infrast_inspected`，零合成点击、`unknown_actions=0`、diff identical（只读切片无可产生 Unknown 的写派发路径）。
- 全量离线门禁：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --locked --no-fail-fast`、`cargo run -p xtask -- schemas --check` 全部 PASS。

## 4. Win11 + MuMu 12 真机验收结果

- 环境：`127.0.0.1:16384`，1280×720；隔离 daemon `--direct-input`。安全导航仅用 2 次单次 `input:tap` grant（每次点击后立即 `policy.revoke`，有效 `grants=0`）：信用交易所总览→主页图标→侧栏“基建”，人工确认停在基建概览页，未点击红点“进驻总览”、通知、收获或任何房间。
- 真机 `InfrastInspect`（`run-1797877869615-01`）：
  - `Completed / infrast_inspected`，1 条 trace：`InfrastEnteredFlag` matched（`InfrastOverview.png`，score `0.9707`），`action=null`、`next=null`，零点击/零换班；
  - 输出 `roomsDetected=["dorm","office","reception","processing"]`，`operators/roomShift/customInfrast/productionRooms/..."=unsupported_feature"`；
  - `infrast:inspect` 单次预算审计 `used_count=0 / remaining=63`；`trace.jsonl` 与 `trace.query` 1 行逐行一致；`control.status` `dispatched_total=2` 仅来自导航两次单点（任务本身零派发）、`in_flight_unknown=0`、`rejected_total=0`；
  - 脱敏诊断包 `diagnosis.export`：`redacted=true`、`screenshot_pixels_included=false`、11 文件、0 PNG，扫描无 token/`write_key`/`Bearer ` 泄漏。
- 真机 `InfrastInspect` 通知图标两种状态（2026-12-22）：
  - 有通知（`run-1797921085626-08`）：`notificationVisible=true`、`notificationScore=0.95389`、`action=null`、零点击。
  - **无通知**（`run-1797930301012-03`）：`completed / infrast_inspected`，1 条 `InfrastEnteredFlag` trace，`action=null`、`dispatch_status=not_sent`；`notificationVisible=false`、`notificationScore=0.19839`（低于阈值，未把无角标概览误报为有通知）；`roomsDetected=["office","reception","processing"]`，其余显式 `unsupported_feature`；零点击。
- 清理：`control.kill_switch` + `daemon.shutdown`；`maad` 进程 0、`daemon*.json` 残留 0、持久化 `policy.json` 有效 grants=0。
- 证据目录：`artifacts/windows-m2-infrast/`（`precheck.png`、`nav-home.png`、`nav-infrast.png`、`catalog.json`、`policy-after-inspect.json`、`control-after-inspect.json`、`diag/`、`daemon*.log`；均 gitignored）。
## 2026-12-22 大厅自动只读导航补验

- `InfrastInspect` 可从已确认大厅经 `InfrastDefault`（`EnterInfrast` 模板）只读导航到基建概览；导航点击使用 `infrast:inspect`（AutoAllow），不使用 `input:*`、不换班、不领取；目标页已在前台时零点击。
- 未知界面、低置信度、单锚点、危险弹窗零点击 fail-closed；导航点击最多 3 次，点击后 800ms 等待 + 最多 10 次仅抓帧轮询（350ms/次）；过渡静态加载画面不额外点击。
- Win11 真机（MuMu 127.0.0.1:16384 / 1280×720）从大厅单独运行 `InfrastInspect`：`run-1797957296637-01`，`completed / infrast_inspected`，2 条 trace：`InfrastDefault` 1 次导航点击、`InfrastEnteredFlag`；零换班/零领取，Policy 审计仅 `infrast:inspect`；截图 `artifacts/windows-m2-a-verify/after-infrast-final.png`。
