# Schema、强类型与诊断约定

所有跨边界（RPC / 事件 / 轨迹 / 任务参数 / 配置 / 校验报告）的数据结构都定义在 `crates/maa-types`，并通过 `schemars` 生成 draft-07 JSON Schema 到 `schemas/`。**代码是唯一事实来源**；改结构体后运行：

```bash
cargo run -p xtask -- schemas          # 重新生成 schemas/*.schema.json
cargo run -p xtask -- schemas --check  # CI：无差异返回 0
```

## 1. Schema 清单（15 个）

| 文件 | 根类型 | 用途 |
| --- | --- | --- |
| `schemas/task-node.schema.json` | `TaskNode` | resource/tasks/**/*.json 中单个任务节点的强类型视图（字段默认值与别名兼容 MAA task schema） |
| `schemas/task-params.schema.json` | `TaskParams`（StartUp） | `task.catalog` 暴露的任务参数 schema（M0 目录占位，M1 执行） |
| `schemas/task-catalog-entry.schema.json` | `TaskCatalogEntry` | 任务目录条目（type / display_name / implemented / params_schema） |
| `schemas/trace-record.schema.json` | `NodeTrace` | 决策轨迹记录（每个节点一次尝试一条） |
| `schemas/event.schema.json` | `EventEnvelope` | 事件总线帧 |
| `schemas/log-record.schema.json` | `LogRecord` | 日志记录 |
| `schemas/config.schema.json` | `CoreConfig` | Core 配置（resource_root、client_variant、daemon.*、ocr.*、vision.*、automation.*、logging.*） |
| `schemas/status.schema.json` | `StatusSnapshot` | `core.status` 结果 / `maa status --json` |
| `schemas/validation-report.schema.json` | `ValidationReport` | `resource.validate` 结果与 `maa` 校验报告 |
| `schemas/frame-info.schema.json` | `FrameInfo` | `core.screenshot` / `frame.get` 返回（M1-A2）：frame_id/run_id/width/height/captured_at/capture_ms/path/original_path/metadata_path/source_frame_id/roi?/crop_path?/bytes_base64? |
| `schemas/run-summary.schema.json` | `RunSummary` | 每次运行摘要（M1-A2）：status/error/failed_node/failed_attempt/failed_reason_code/last_action/steps/trace_count/trace_file/summary_file/timestamps |
| `schemas/trace-query-result.schema.json` | `TraceQueryResult` | `trace.query` 自足响应（M1-A2）：schema_version/query/run_summary?/traces[]/failure?（P0-B 追加可选 `FailureReport` 定义） |
| `schemas/policy-status.schema.json` | `PolicyStatus` | `policy.status` / `core.status.policy`（P0-A）：capabilities/grants/remaining/recent_audit/persistent_file/persistent_retained/max_grants |
| `schemas/grant-request.schema.json` | `GrantRequest` | `policy.grant` 请求（P0-A）：capability/subject/scope/effect/budget/conditions/reason/ttl_seconds/run_id |
| `schemas/automation-config.schema.json` | `AutomationConfig` | `automation.configure` / `automation.status.config`（P1）：默认全部关闭的自愈/通知/定时配置 |

`maa-schema` 还提供 `validate_task_node(&Value)` 与 `generate_all()`（`rpc.discover.schemas` 即返回这 15 个 schema）。

## 2. 任务节点（`TaskNode`）与校验

- 字段：`algorithm`、`template`（单字符串或数组）、`templThreshold`（数值或数组）、`roi`（`[x,y,w,h]`，1280×720 基线坐标）、`next`/`sub`/`exceededNext`/`onErrorNext`/`reduceOtherTimes`、`maxTimes`、`timeout`、`preDelay`/`postDelay`（毫秒）、`action`、`specificRect`、`baseTask`、`doc`、`text`（OcrDetect）等；解析使用 `serde` 别名与默认值，未知字段被忽略（兼容上游 JSON）。
- 合并规则（`maa-resource`）：读取 `tasks/**/*.json` 递归文件（按路径排序）+ `global/<variant>/resource/tasks/**/*.json` overlay；同一节点名后出现且**含 `baseTask` 时整体替换**，否则**字段级合并**；同文件内 `serde` 类型错误立即报 `TaskNodeError`。
- 模板解析：`MatchTemplate` 节点若显式给出 `template` 则缺失为 **error** `MissingTemplate`；未显式给出时默认 `任务名.png`（basename 查索引），缺失仅 **warning** `MissingDefaultTemplate`（继承前缀规则在 M0 只部分建模，见警告文案）。`templates` 支持相对 `template/` 的相对路径或唯一 basename。
- 引用检查：`next`/`sub`/`exceededNext`/`onErrorNext`/`reduceOtherTimes` 中 `#` 开头、`Stop`、含 `()#+*^ ` 视为动态跳过；`@` 后缀取右侧部分回退检查；`template@variant` 形式的节点名不存在时记 `UnresolvedRef` **warning**。
- 官方快照（`resource.lock` commit `bf524a20b2c1028940f9fa00aeb46e11de65bde9`，CN）基线：`files=91, nodes=4076, templates=2918, match_template_nodes=2116, explicit_template_refs=1514, default_template_refs=903, dynamic_refs=1153, unresolved_refs=135, missing_default_templates=130, errors=0, warnings=285`。

## 3. 校验诊断（`ValidationDiagnostic`）

`{code, severity("error"|"warning"), message, file?, node?, json_path?}`。`json_path` 统一为「JsonPath 风格」定位：

| 诊断 code | 级别 | json_path 约定 | 示例 |
| --- | --- | --- | --- |
| `ResourceRootMissing` | error | `$` | `$` |
| `ParseError` | error | `$`（文件级错误，`file` 指出文件） | `$` |
| `TaskNodeError` | error | `$.nodes["<name>"].<field>`（字段级 serde 路径，由 `serde_path_to_error` 得出；节点非对象时无字段后缀） | `$.nodes["A"].next`、`$.nodes["A"].maxTimes` |
| `MissingTemplate` | error | `$.nodes["<name>"].template` | `$.nodes["A"].template` |
| `MissingDefaultTemplate` | warning | `$.nodes["<name>"].template` | — |
| `UnresolvedRef` | warning | `$.nodes["<name>"].<field>[<index>]` | `$.nodes["A"].next[1]` |
| `UnresolvedBaseTask` | warning | `$.nodes["<name>"].baseTask` | — |
| `MissingResourceFile` | error | `$.ocr.files["<相对路径>"]` | `$.ocr.files["PaddleOCR/det/inference.onnx"]` |
| `ModelDigestMismatch` | error | `$.ocr.det.version` / `$.ocr.rec.version` / `$.ocr.det.inference_onnx_sha256` / `$.ocr.rec.inference_onnx_sha256` / `$.ocr.keys.sha256`（`file` 指出 manifest 或 `resource.lock`） | — |

负例覆盖：`crates/maa-resource/tests/negative.rs`（14 个场景，全部断言 `code + json_path`），包括语法错误、非对象根、非对象节点、字段类型错（`next` 字符串、`maxTimes` 字符串）、显式模板缺失、OCR 模型/`ocr_config.json` 缺失、manifest 摘要不符、lock 版本/摘要不符、未解析引用索引路径、`@` 回退解析。

OCR 摘要校验：`PaddleOCR/rec/version.txt` 内含 `ONNX SHA-256` 与 `Dictionary SHA-256` 清单，加载时与 `rec/inference.onnx`、`rec/keys.txt` 实测 SHA-256 比对并置 `ocr.digests_checked=true`；传入 `resource.lock` 时再核对 `det_version/rec_version/rec_onnx_sha256/rec_keys_sha256/det_onnx_sha256`。M0 锁定值：det `PP-OCRv6_small_det_infer`、rec `PP-OCRv6_small_rec_infer`，哈希见 `resource.lock`。

## 3.1 帧与运行摘要（M1-A2）

- `FrameInfo`（`schemas/frame-info.schema.json`）：`frame_id, run_id, width, height, captured_at, capture_ms?, path, original_path, metadata_path, source_frame_id, roi?: [x,y,w,h], crop_path?, bytes_base64?`。`path` 恒为当前可查看图片绝对路径；`frame.get` 带 ROI 时返回裁剪图路径 `crop_path`、实际像素坐标 `roi`（越界已 clamp）、`source_frame_id` 原 frame_id；`bytes_base64` 仅在 `delivery="base64"` 出现。帧 PNG 与同名 `.json` 落盘在 `<state_dir>/frames/<run_id>/`。
- `RunSummary`（`schemas/run-summary.schema.json`）：`run_id, task_id, task_type, chain, status(running|completed|failed|stopped), started_at, finished_at?, steps, trace_count, error?, reason?, failed_node?, failed_attempt?, failed_reason_code?, last_action?, last_trace_seq?, trace_file?, summary_file?`。
- `TraceQueryResult`（`schemas/trace-query-result.schema.json`）：`schema_version, query{run_id?, task_id?, node?, since_seq?, limit?, run_id_inferred?}, run_summary?, traces[], failure?: FailureReport`。`trace.query` 默认 limit 200（clamp 1..2000），响应自身足以回答“哪步失败/分支原因/动作结果”，无需另读 GUI 日志。`failure` 为 P0-B 追加的可选字段（`#[serde(default)]`）：`category, summary, last_successful_node?, first_failed_node?, evidence?, roi?, score?, ocr_text?, candidates[], dispatch_status, verification, action_outcome{dispatch_status, verification}, device_state, control_state, policy_state, suggested_action`；旧 fixture 无该字段仍可反序列化并通过 schema 校验。

## 4. `NodeTrace`（决策轨迹，AI 可解释核心）

`schemas/trace-record.schema.json`，Rust 类型 `maa_types::trace::NodeTrace`：

```
NodeTrace {
  seq: u64, ts: RFC3339, run_id, task_id: i32, task_type, chain,
  node, attempt: u32, frame_id: Option<String>,
  observation: { algorithm, roi: Option<[x,y,w,h]>, params: Value,
                 result: { matched, score, threshold, rect: Option<[x,y,w,h]>,
                           ocr: Option<Value>, alternatives: [Value], error: Option<String> },
                 elapsed_ms },
  decision: { outcome: "matched"|"unmatched"|"error", reason_code, reason,
              next: Option<String>, candidates: [String] },
  action: Option<{ kind, params, point: Option<[x,y]>, ok, error, elapsed_ms }>
}
```

- 每次节点尝试产生一条（`attempt` 从 1 递增，重试同节点时 `decision.next` 指向自身并在 `reason` 追加 `attempt/maxTimes`）。
- 动作：`ClickSelf`（点 `observation.result.rect` 中心，坐标取帧像素绝对坐标，f64）、`ClickRect`（`specificRect` 缩放后的中心）、`DoNothing`、`Stop`；其它动作记 `ok=false` → `action_failed`。
- `reason_code` 取值（`maa-task`）：
  - 命中：`matched`（`outcome="matched"`）；
  - 未命中：`score_below_threshold`（附 bestTemplate/score/threshold）、`template_not_found`（`observation.result.error` 非空）、`ocr_mismatch`、`unmatched`；
  - 失败/超限：`max_times_exceeded`（走 `exceededNext`；无可用目标则 Failed/Timeout）、`timeout`（走 `onErrorNext`）、`on_error_next_unresolved`、`next_unresolved`、`unsupported_algorithm`、`invalid_params`、`ocr_unavailable`、`recognition_error`、`capture_failed`、`action_failed`；
  - `decision` 无法解析到具体节点而链自然结束时 `outcome.status = Completed`。
- 验证：`crates/maa-task/tests/engine.rs::traces_validate_against_trace_record_schema` 用 `jsonschema`（draft-07）对正常链路 4 条 trace + error trace 共 5 条逐一校验通过。

## 5. 配置（`CoreConfig`，`schemas/config.schema.json`）

所有分组均 `#[serde(default)]`，缺省字段使用默认值；M0 `config.get` 返回当前生效配置（`daemon` 启动参数会覆盖 `ws_port`、`client_variant`、`resource_root`），`config.patch` 在 M1-A2 实现（白名单校验 + 深度合并 + 范围校验；`trace.trace_dir` 运行期不可改；不落盘）。

| 字段 | 默认 | 说明 |
| --- | --- | --- |
| `resource_root?` | `null` | resource 根目录；启动参数 `--resource` > `$MAA_RS_RESOURCE` > 此字段 > 默认 `./vendor/MaaAssistantArknights/resource` |
| `client_variant` | `"CN"` | `CN` / `YoStarEN` / `YoStarJP` / `YoStarKR` / `txwy` |
| `log_level` | `"info"` | 日志级别 |
| `ocr` | `{max_concurrency: 1, intra_threads: null, preload: false}` | `intra_threads: null` 表示自动 `max(1, 物理核数-1)` 上限 4；`preload` M1 预热模型 |
| `vision` | `{max_concurrency: 2}` | 模板匹配并发上限 |
| `trace` | `{keep_frames: 32, save_all_frames: false, trace_dir: null}` | NodeTrace 关联帧保留策略；A2 仅校验/保存（1..=512），磁盘淘汰策略未实现；`trace_dir` 为 state_dir 覆盖项（运行期不可 patch） |
| `daemon` | `{keep_alive_on_gui_exit: true, ws_port: 0}` | `ws_port=0` 随机端口；GUI 关闭时默认保留 daemon |
| `connection?` | `null` | `{adb_path?, address, config}`；作为 `core.connect` 的参数回退，可用 `config.patch` 运行时改 |
| `keep_artifacts` | `true` | 配置项（白名单允许 patch）；A2 尚未据此删除产物 |

> 以 `schemas/config.schema.json` 为机器可读事实来源。
