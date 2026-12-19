//! M2: static coverage scan of the daily task resources
//! (`Fight`, `Recruit`, `Infrast`, `Mall`, `Mission/Award`).
//!
//! Reuses the M1-A0 conservative ProcessTask closure scanner. Entry lists are
//! over-approximated by scanning each task's `*Begin` entry plus the root task
//! node when present. `Mission` has no key in `tasks.json`; MAA models mission
//! rewards through `Award` / `AwardBegin`, which is recorded explicitly.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{bail, Result};
use maa_resource::{ClientVariant, ResourceLock, ResourceSet};
use serde::Serialize;

use crate::startup_coverage::{scan_with_entries, ClassRow};

#[derive(Debug, Clone, Copy)]
pub struct DailyTaskSpec {
    pub name: &'static str,
    pub entries: &'static [&'static str],
    pub note: &'static str,
}

pub const M2_TASKS: [DailyTaskSpec; 6] = [
    DailyTaskSpec {
        name: "Fight",
        entries: &["FightBegin", "Fight"],
        note: "关卡/终端流程；依赖关卡配置，垂直切片暂不选",
    },
    DailyTaskSpec {
        name: "Recruit",
        entries: &["RecruitBegin", "Recruit"],
        note: "公开招募/寻访；依赖招募位与许可",
    },
    DailyTaskSpec {
        name: "Infrast",
        entries: &["InfrastBegin", "Infrast"],
        note: "基建换班；依赖设施/干员/排班配置",
    },
    DailyTaskSpec {
        name: "Mall",
        entries: &["MallBegin", "Mall"],
        note: "信用商店；不消耗理智",
    },
    DailyTaskSpec {
        name: "Mission",
        entries: &["AwardBegin", "Award"],
        note:
            "tasks.json 无 Mission 键；MAA 以 Award/AwardBegin 表示任务奖励（需在 M2 接口层映射）",
    },
    DailyTaskSpec {
        name: "Award",
        entries: &["AwardBegin", "Award"],
        note: "任务奖励领取；不消耗理智",
    },
];

#[derive(Debug, Clone, Serialize)]
pub enum Evidence {
    Implemented,
    Verified,
    Unsupported,
    Unknown,
}
fn evidence(key: &str, status: &str) -> Evidence {
    match status {
        "supported_m1"
            if matches!(
                key,
                "baseTask"
                    | "next"
                    | "onErrorNext"
                    | "exceededNext"
                    | "reduceOtherTimes"
                    | "fullMatch"
                    | "maskRange"
                    | "ClickRect"
            ) =>
        {
            Evidence::Verified
        }
        "supported_m1" => Evidence::Implemented,
        "needs_m2_impl" => Evidence::Unsupported,
        _ => Evidence::Unknown,
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct M2ClassRow {
    /// Verified means covered by a named offline fixture, not a device or every resource.
    pub evidence: Evidence,
    pub name: String,
    pub count: usize,
    pub status: String,
    pub note: String,
    pub nodes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct M2TaskCoverage {
    pub task: String,
    pub entries: Vec<String>,
    pub note: String,
    pub executable_nodes: usize,
    pub inherited_bases: usize,
    pub scanned_nodes: usize,
    pub edge_count: usize,
    pub unresolved: Vec<String>,
    pub gaps: Vec<String>,
    pub algorithms: Vec<M2ClassRow>,
    pub actions: Vec<M2ClassRow>,
    pub fields: Vec<M2ClassRow>,
}

#[derive(Debug, Clone, Serialize)]
pub struct M2CoverageReport {
    pub schema_version: u32,
    pub client_variant: String,
    pub resource_commit: Option<String>,
    pub tasks: Vec<M2TaskCoverage>,
    pub union_algorithms: Vec<M2ClassRow>,
    pub union_actions: Vec<M2ClassRow>,
    pub union_fields: Vec<M2ClassRow>,
    pub unresolved: Vec<String>,
    pub unclassified: Vec<String>,
}

fn algorithm_status(name: &str) -> (&'static str, &'static str) {
    match name {
        "MatchTemplate" => (
            "supported_m1",
            "M1 引擎已实现（含 maskRange/method/colorScales/colorWithClose/pureColor）",
        ),
        "OcrDetect" => (
            "supported_m1",
            "M1 引擎已实现（contains/fullMatch；ocrReplace 等字段见字段表）",
        ),
        "JustReturn" => ("supported_m1", "M1 引擎已实现"),
        "FeatureMatch" => ("needs_m2_impl", "M1 引擎未实现 FeatureMatch"),
        _ => ("unclassified", "未知算法：需要更新 M2 分类表"),
    }
}

fn action_status(name: &str) -> (&'static str, &'static str) {
    match name {
        "ClickSelf" => ("supported_m1", "点击识别结果中心（支持 rectMove）"),
        "ClickRect" => ("supported_m1", "点击 specificRect 中心"),
        "DoNothing" => ("supported_m1", "无设备动作"),
        "Stop" => ("supported_m1", "结束任务链"),
        "Swipe" => (
            "supported_m1",
            "specificRect→rectMove 滑动（specialParams=时长；highResolutionSwipeFix=true 未实现）",
        ),
        "Input" => ("needs_m2_impl", "文本输入动作，M1 明确 unsupported_action"),
        "StartApp" | "StartGame" | "ExitGame" => {
            ("needs_m2_impl", "冷启动/退出客户端，不在 M1 范围")
        }
        _ => ("unclassified", "未知动作：需要更新 M2 分类表"),
    }
}

fn field_status(key: &str) -> (&'static str, &'static str) {
    match key {
        "algorithm" => ("supported_m1", "识别算法选择"),
        "action" => ("supported_m1", "命中动作"),
        "next" => ("supported_m1", "候选列表与表达式/前缀/模板展开"),
        "sub" => ("supported_m1", "子任务链递归；支持 subErrorIgnored"),
        "subErrorIgnored" => ("supported_m1", "子任务失败忽略"),
        "preDelay" => ("supported_m1", "识别前延迟（可取消）"),
        "postDelay" => ("supported_m1", "动作后延迟（可取消）"),
        "maxTimes" => ("supported_m1", "节点最大尝试次数"),
        "exceededNext" => ("supported_m1", "超过 maxTimes 跳转"),
        "onErrorNext" => ("supported_m1", "超时跳转"),
        "timeout" => ("supported_m1", "节点超时"),
        "roi" => ("supported_m1", "ROI（1280×720 基准缩放）"),
        "rectMove" => ("supported_m1", "ClickSelf/Swipe 目标偏移"),
        "specificRect" => ("supported_m1", "ClickRect/Swipe 起点"),
        "specialParams" => (
            "supported_m1",
            "Swipe 时长；其他扩展参数运行期显式 unsupported",
        ),
        "template" => ("supported_m1", "模板文件（单值/数组）"),
        "templThreshold" => ("supported_m1", "模板阈值（单值/数组）"),
        "maskRange" => ("supported_m1", "模板灰度掩码"),
        "colorScales" => ("supported_m1", "RGB/HSVCount 色域计数"),
        "colorWithClose" => ("supported_m1", "色域计数闭运算"),
        "pureColor" => ("supported_m1", "纯色匹配"),
        "method" => ("supported_m1", "模板匹配方法（Ccoeff/HSVCount/RGBCount）"),
        "text" => ("supported_m1", "OCR 期望文本列表"),
        "fullMatch" => ("supported_m1", "OCR 整行精确匹配"),
        "baseTask" => ("supported_m1", "完整字段/列表继承"),
        "reduceOtherTimes" => ("supported_m1", "跨节点次数削减（含表达式/乘数）"),
        "highResolutionSwipeFix" => ("needs_m2_impl", "true 时运行期显式 unsupported_feature"),
        "cache" => ("needs_m2_impl", "true 时运行期显式 unsupported_feature"),
        "nmsDistance" => ("needs_m2_impl", "非 0 时运行期显式 unsupported_feature"),
        "ocrReplace" => ("needs_m2_impl", "OCR 正则替换未实现"),
        "replaceFull" => ("needs_m2_impl", "替换后全文匹配未实现"),
        "isAscii" => ("needs_m2_impl", "ASCII 限定未实现"),
        "orderBy" => ("needs_m2_impl", "OCR 多结果排序未实现"),
        "withoutDet" => ("needs_m2_impl", "跳过检测未实现"),
        "useRaw" => ("needs_m2_impl", "原始识别结果未实现"),
        "binThreshold" => ("needs_m2_impl", "二值化阈值未实现"),
        "inputText" => ("needs_m2_impl", "Input 文本动作未实现"),
        "count" => ("needs_m2_impl", "字段尚未接入 M1 引擎"),
        "ratio" => ("needs_m2_impl", "字段尚未接入 M1 引擎"),
        "detector" => ("needs_m2_impl", "检测器选择尚未接入 M1 引擎"),
        _ => ("unclassified", "未知语义字段：需要更新 M2 分类表"),
    }
}

fn map_rows(
    rows: &[ClassRow],
    mapper: fn(&str) -> (&'static str, &'static str),
) -> Vec<M2ClassRow> {
    rows.iter()
        .map(|r| {
            let (status, note) = mapper(&r.name);
            M2ClassRow {
                evidence: evidence(&r.name, status),
                name: r.name.clone(),
                count: r.count,
                status: status.to_string(),
                note: note.to_string(),
                nodes: r.nodes.clone(),
            }
        })
        .collect()
}

pub fn scan_daily(
    nodes: &std::collections::BTreeMap<String, maa_types::task::TaskNode>,
    variant: ClientVariant,
    resource_commit: Option<String>,
) -> Result<M2CoverageReport> {
    let mut tasks = Vec::new();
    let mut union_algo_nodes: std::collections::BTreeMap<String, BTreeSet<String>> =
        Default::default();
    let mut union_action_nodes: std::collections::BTreeMap<String, BTreeSet<String>> =
        Default::default();
    let mut union_field_nodes: std::collections::BTreeMap<String, BTreeSet<String>> =
        Default::default();
    let mut all_unresolved: BTreeSet<String> = BTreeSet::new();
    let mut all_unclassified: BTreeSet<String> = BTreeSet::new();

    for spec in M2_TASKS {
        let raw = scan_with_entries(
            nodes,
            spec.name,
            spec.entries.iter().map(|s| s.to_string()).collect(),
            variant,
            resource_commit.clone(),
        )?;
        for u in &raw.unresolved {
            all_unresolved.insert(u.clone());
        }
        let algorithms = map_rows(&raw.algorithms, algorithm_status);
        let actions = map_rows(&raw.actions, action_status);
        let fields: Vec<M2ClassRow> = raw
            .fields
            .iter()
            .map(|r| {
                let (status, note) = field_status(&r.name);
                if status == "unclassified" {
                    all_unclassified.insert(r.name.clone());
                }
                M2ClassRow {
                    evidence: evidence(&r.name, status),
                    name: r.name.clone(),
                    count: r.count,
                    status: status.to_string(),
                    note: note.to_string(),
                    nodes: r.nodes.clone(),
                }
            })
            .collect();
        for r in &algorithms {
            if r.status == "unclassified" {
                all_unclassified.insert(format!("algorithm:{}", r.name));
            }
            union_algo_nodes
                .entry(r.name.clone())
                .or_default()
                .extend(r.nodes.iter().cloned());
        }
        for r in &actions {
            if r.status == "unclassified" {
                all_unclassified.insert(format!("action:{}", r.name));
            }
            union_action_nodes
                .entry(r.name.clone())
                .or_default()
                .extend(r.nodes.iter().cloned());
        }
        for r in &fields {
            union_field_nodes
                .entry(r.name.clone())
                .or_default()
                .extend(r.nodes.iter().cloned());
        }
        let mut gaps: Vec<String> = Vec::new();
        for r in algorithms.iter().chain(actions.iter()).chain(fields.iter()) {
            if r.status != "supported_m1" && r.status != "documentation_ignored" {
                gaps.push(format!("{} ({})", r.name, r.status));
            }
        }
        tasks.push(M2TaskCoverage {
            task: spec.name.to_string(),
            entries: raw.entry_tasks.clone(),
            note: spec.note.to_string(),
            executable_nodes: raw.summary.executable_raw_nodes,
            inherited_bases: raw.summary.inherited_base_nodes,
            scanned_nodes: raw.summary.scanned_raw_nodes,
            edge_count: raw.summary.edge_count,
            unresolved: raw.unresolved.clone(),
            gaps,
            algorithms,
            actions,
            fields,
        });
    }

    let to_union = |map: std::collections::BTreeMap<String, BTreeSet<String>>,
                    mapper: fn(&str) -> (&'static str, &'static str)| {
        map.into_iter()
            .map(|(name, nodes)| {
                let (status, note) = mapper(&name);
                let nodes: Vec<String> = nodes.into_iter().collect();
                M2ClassRow {
                    evidence: evidence(&name, status),
                    count: nodes.len(),
                    name,
                    status: status.to_string(),
                    note: note.to_string(),
                    nodes,
                }
            })
            .collect::<Vec<_>>()
    };
    let union_fields: Vec<M2ClassRow> = union_field_nodes
        .into_iter()
        .map(|(name, nodes)| {
            let (status, note) = field_status(&name);
            let nodes: Vec<String> = nodes.into_iter().collect();
            M2ClassRow {
                evidence: evidence(&name, status),
                count: nodes.len(),
                name,
                status: status.to_string(),
                note: note.to_string(),
                nodes,
            }
        })
        .collect();

    Ok(M2CoverageReport {
        schema_version: 1,
        client_variant: variant.as_str().to_string(),
        resource_commit,
        tasks,
        union_algorithms: to_union(union_algo_nodes, algorithm_status),
        union_actions: to_union(union_action_nodes, action_status),
        union_fields,
        unresolved: all_unresolved.into_iter().collect(),
        unclassified: all_unclassified.into_iter().collect(),
    })
}

fn node_list(nodes: &[String]) -> String {
    if nodes.is_empty() {
        return "-".to_string();
    }
    if nodes.len() <= 8 {
        nodes
            .iter()
            .map(|n| format!("`{n}`"))
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        let head = nodes
            .iter()
            .take(6)
            .map(|n| format!("`{n}`"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("{head} … 等 {} 个", nodes.len())
    }
}

pub fn render_markdown(report: &M2CoverageReport) -> String {
    let mut md = String::new();
    md.push_str("# M2 日常任务资源覆盖扫描\n\n");
    md.push_str("> 由 `cargo run -p xtask -- m2-coverage` 生成（静态保守闭包；与 M1-A0 使用同一展开器）。\n");
    md.push_str("> 状态口径：`supported_m1` = 当前 M1 引擎已实现；`needs_m2_impl` = 当前明确缺项（运行期必须显式 `unsupported_*` 或先实现）；`unclassified` = 需补分类表。\n\n");
    md.push_str(&format!(
        "- client variant: `{}`\n- resource commit: `{}`\n- 扫描任务数: {}\n- 未解析引用: {}\n- 未归类项: {}\n\n",
        report.client_variant,
        report.resource_commit.as_deref().unwrap_or("unknown"),
        report.tasks.len(),
        report.unresolved.len(),
        report.unclassified.len()
    ));

    md.push_str("## 1. 任务入口与闭包规模\n\n");
    md.push_str("| 任务 | 扫描入口 | 可执行节点 | 继承基节点 | 扫描节点 | 边 | 未解析 | 缺项数 | 说明 |\n| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |\n");
    for t in &report.tasks {
        md.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            t.task,
            t.entries
                .iter()
                .map(|e| format!("`{e}`"))
                .collect::<Vec<_>>()
                .join(", "),
            t.executable_nodes,
            t.inherited_bases,
            t.scanned_nodes,
            t.edge_count,
            t.unresolved.len(),
            t.gaps.len(),
            t.note
        ));
    }

    md.push_str("\n## 2. 合并归类（算法 / 动作 / 字段）\n\n");
    let render_union = |title: &str, rows: &[M2ClassRow], md: &mut String| {
        md.push_str(&format!("### {title}\n\n"));
        md.push_str(
            "| 名称 | 出现节点数 | 状态 | 说明 | 节点 |\n| --- | ---: | --- | --- | --- |\n",
        );
        for r in rows {
            md.push_str(&format!(
                "| `{}` | {} | `{}` | {} | {} |\n",
                r.name,
                r.count,
                r.status,
                r.note,
                node_list(&r.nodes)
            ));
        }
        md.push('\n');
    };
    render_union("算法", &report.union_algorithms, &mut md);
    render_union("动作", &report.union_actions, &mut md);
    render_union("字段", &report.union_fields, &mut md);

    md.push_str("## 3. 按任务缺项\n\n");
    for t in &report.tasks {
        md.push_str(&format!("### {}\n\n", t.task));
        if t.gaps.is_empty() {
            md.push_str("- 缺项：无（当前闭包内算法/动作/字段均为 `supported_m1`）\n");
        } else {
            md.push_str(&format!("- 缺项：{}\n", t.gaps.join("、")));
        }
        md.push_str("- 算法：");
        md.push_str(
            &t.algorithms
                .iter()
                .map(|r| format!("`{}`×{} `{}`", r.name, r.count, r.status))
                .collect::<Vec<_>>()
                .join("；"),
        );
        md.push_str("\n- 动作：");
        md.push_str(
            &t.actions
                .iter()
                .map(|r| format!("`{}`×{} `{}`", r.name, r.count, r.status))
                .collect::<Vec<_>>()
                .join("；"),
        );
        md.push_str("\n- 字段：");
        md.push_str(
            &t.fields
                .iter()
                .map(|r| format!("`{}`×{} `{}`", r.name, r.count, r.status))
                .collect::<Vec<_>>()
                .join("；"),
        );
        md.push_str("\n\n");
    }

    if !report.unresolved.is_empty() {
        md.push_str("## 4. 未解析引用\n\n");
        for u in &report.unresolved {
            md.push_str(&format!("- `{u}`\n"));
        }
        md.push('\n');
    }
    md.push_str(
        "## 4. 任务级参数/配置依赖与显式未支持项（人工核对）\n\n\
静态闭包 0 缺项仅表示 `tasks.json` 图内的算法/动作/字段均已被 M1 引擎覆盖；各日常任务的实际运行仍依赖任务级参数与配置（不在资源闭包内）：\n\n\
| 任务 | 任务级输入/配置 | 当前 M2 状态 |\n\
| --- | --- | --- |\n\
| Fight | 关卡/终端配置、理智检查、作战参数 | 未实现；`task.append` 显式 `unsupported_capability` |\n\
| Recruit | 招募位/许可/加急许可、公开招募与寻访参数 | 未实现；`task.append` 显式 `unsupported_capability` |\n\
| Infrast | 基建顺序、设施/干员/排班配置 | 未实现；`task.append` 显式 `unsupported_capability` |\n\
| Mall | 信用商店购买策略（shopping/buy_first/blacklist 等） | 未实现；`task.append` 显式 `unsupported_capability` |\n\
| Mission | tasks.json 无 `Mission` 键 | 显式 `unsupported_capability` 并提示使用 `Award`（`alias_of=Award`），不静默跳过 |\n\
| Award | 切片仅接受 `{}`；扩展参数（`award` 等）未实现 | **M2 垂直切片已实现**：CLI 完成 + GUI 勾选/运行/停止真机通过；非空参数显式 `unsupported_capability` |\n",
    );
    md
}

pub fn run_for_workspace(
    resource: &Path,
    variant: ClientVariant,
    lock: Option<&ResourceLock>,
) -> Result<M2CoverageReport> {
    let set = ResourceSet::load(resource, variant, lock)
        .map_err(|e| anyhow::anyhow!("load resource {}: {e}", resource.display()))?;
    let commit = lock.map(|l| l.upstream.commit.clone());
    scan_daily(&set.nodes, variant, commit)
}

pub fn ensure_clean(report: &M2CoverageReport) -> Result<()> {
    if !report.unresolved.is_empty() {
        bail!(
            "m2 coverage has {} unresolved reference(s): {}",
            report.unresolved.len(),
            report.unresolved.join(", ")
        );
    }
    if !report.unclassified.is_empty() {
        bail!(
            "m2 coverage has {} unclassified item(s): {}",
            report.unclassified.len(),
            report.unclassified.join(", ")
        );
    }
    Ok(())
}

pub fn report_to_json(report: &M2CoverageReport) -> Result<String> {
    Ok(format!("{}\n", serde_json::to_string_pretty(report)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn m2_cn_resource_scan_is_clean_and_classified() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf();
        let report = run_for_workspace(
            &root.join("vendor/MaaAssistantArknights/resource"),
            ClientVariant::Cn,
            None,
        )
        .unwrap();
        ensure_clean(&report).unwrap();
        assert_eq!(report.tasks.len(), 6);
        assert!(report.tasks.iter().all(|t| t.scanned_nodes > 0));
    }
}
