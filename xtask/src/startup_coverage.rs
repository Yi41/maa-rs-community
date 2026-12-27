//! A0: static coverage scan of the upstream `StartUp` ProcessTask closure.
//!
//! The entry task list is copied from upstream
//! `src/MaaCore/Task/Interface/StartUpTask.cpp`:
//! `{ "StartAtHome", "StartWithSanity", "SwitchTheme@ToggleSettingsMenu", "StartUpBegin" }`.
//! The scan models MAA's task-list virtual syntax (`#next`, `#back`, `#self`, `@`
//! template tasks, `baseTask` inheritance, `+`/`^` expressions) conservatively:
//! every statically reachable node is included (over-approximation, never silent
//! skipping). Anything that cannot be classified fails the scan.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;

use anyhow::{bail, Context, Result};
use maa_resource::{ClientVariant, ResourceLock, ResourceSet};
use maa_types::task::TaskNode;
use serde::Serialize;

/// Entry list taken verbatim from upstream `StartUpTask.cpp` (ProcessTask part).
pub const STARTUP_ENTRY_TASKS: [&str; 4] = [
    "StartAtHome",
    "StartWithSanity",
    "SwitchTheme@ToggleSettingsMenu",
    "StartUpBegin",
];

const LIST_FIELDS: [&str; 5] = [
    "next",
    "sub",
    "exceededNext",
    "onErrorNext",
    "reduceOtherTimes",
];
const SCAN_FIELDS: [&str; 4] = ["next", "sub", "exceededNext", "onErrorNext"];

#[derive(Debug, Clone, Default, Serialize)]
pub struct Lists {
    pub next: Vec<String>,
    pub sub: Vec<String>,
    pub exceeded_next: Vec<String>,
    pub on_error_next: Vec<String>,
    pub reduce_other_times: Vec<String>,
}

impl Lists {
    fn field(&self, field: &str) -> &Vec<String> {
        match field {
            "next" => &self.next,
            "sub" => &self.sub,
            "exceededNext" => &self.exceeded_next,
            "onErrorNext" => &self.on_error_next,
            "reduceOtherTimes" => &self.reduce_other_times,
            _ => unreachable!("unknown list field {field}"),
        }
    }

    fn field_mut(&mut self, field: &str) -> &mut Vec<String> {
        match field {
            "next" => &mut self.next,
            "sub" => &mut self.sub,
            "exceededNext" => &mut self.exceeded_next,
            "onErrorNext" => &mut self.on_error_next,
            "reduceOtherTimes" => &mut self.reduce_other_times,
            _ => unreachable!("unknown list field {field}"),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Edge {
    pub from: String,
    pub field: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct NodeRow {
    pub node: String,
    /// `executable` or `inherited_base`.
    pub role: String,
    pub algorithm: String,
    pub action: String,
    pub base_task: Option<String>,
    pub template_base: Option<String>,
    /// Implicit template aliases normalised onto this raw node (e.g. `StartUp@GameStart`).
    pub aliases: Vec<String>,
    pub fields: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClassRow {
    pub name: String,
    pub count: usize,
    pub status: String,
    pub note: String,
    pub nodes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Decision {
    pub id: String,
    pub topic: String,
    /// `closure_external` or `closure_internal`.
    pub scope: String,
    pub evidence: Vec<String>,
    pub decision_required: String,
    pub recommendation: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub alias_count: usize,
    pub executable_raw_nodes: usize,
    pub inherited_base_nodes: usize,
    pub scanned_raw_nodes: usize,
    pub edge_count: usize,
    pub unresolved_count: usize,
    pub unclassified_field_count: usize,
    pub dynamic_expression_count: usize,
    pub algorithms: BTreeMap<String, usize>,
    pub actions: BTreeMap<String, usize>,
    pub fields: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StartupCoverageReport {
    pub schema_version: u32,
    pub start: String,
    pub client_variant: String,
    pub resource_commit: Option<String>,
    pub entry_tasks: Vec<String>,
    pub summary: Summary,
    pub algorithms: Vec<ClassRow>,
    pub actions: Vec<ClassRow>,
    pub fields: Vec<ClassRow>,
    /// Documentation-only keys (`Doc`, `doc`, `Doc2`, `*_Doc`, ...) seen in the closure.
    pub documentation_fields: Vec<ClassRow>,
    pub decisions: Vec<Decision>,
    pub dynamic_expressions: Vec<String>,
    pub unresolved: Vec<String>,
    pub unclassified_fields: Vec<String>,
    pub nodes: Vec<NodeRow>,
    pub edges: Vec<Edge>,
}

pub fn scan_startup(
    nodes: &BTreeMap<String, TaskNode>,
    start: &str,
    variant: ClientVariant,
    resource_commit: Option<String>,
) -> Result<StartupCoverageReport> {
    let entry_tasks: Vec<String> = if start == "StartUp" {
        STARTUP_ENTRY_TASKS.iter().map(|s| s.to_string()).collect()
    } else {
        vec![start.to_string()]
    };
    scan_with_entries(nodes, start, entry_tasks, variant, resource_commit)
}

pub fn scan_with_entries(
    nodes: &BTreeMap<String, TaskNode>,
    start: &str,
    entry_tasks: Vec<String>,
    variant: ClientVariant,
    resource_commit: Option<String>,
) -> Result<StartupCoverageReport> {
    let mut scanner = Scanner::new(nodes);
    scanner.run(&entry_tasks);

    // Resolve dependency raw nodes (inheritance bases) and compute rows.
    let mut all_nodes: BTreeSet<String> = scanner.executable.clone();
    all_nodes.extend(scanner.inherited.iter().cloned());

    let mut node_rows = Vec::new();
    let mut algo_nodes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut action_nodes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut field_nodes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut doc_nodes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut unclassified: BTreeSet<String> = BTreeSet::new();

    for name in &all_nodes {
        let node = nodes
            .get(name)
            .with_context(|| format!("internal: scanned node `{name}` missing from resource"))?;
        let algorithm = scanner.resolve_attr(name, "algorithm", "MatchTemplate");
        let action = scanner.resolve_attr(name, "action", "DoNothing");
        let base_task = node
            .base_task
            .clone()
            .filter(|b| !b.is_empty() && b != "#none");
        let template_base = scanner.find_template_base(name).map(|(_, b)| b);
        let aliases = scanner
            .aliases
            .get(name)
            .map(|s| s.iter().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        let keys = present_field_keys(node);
        for k in &keys {
            if is_doc_field(k) {
                doc_nodes.entry(k.clone()).or_default().push(name.clone());
            } else if field_status(k).is_none() {
                unclassified.insert(k.clone());
                field_nodes.entry(k.clone()).or_default().push(name.clone());
            } else {
                field_nodes.entry(k.clone()).or_default().push(name.clone());
            }
        }
        node_rows.push(NodeRow {
            node: name.clone(),
            role: if scanner.executable.contains(name) {
                "executable".to_string()
            } else {
                "inherited_base".to_string()
            },
            algorithm: algorithm.clone(),
            action: action.clone(),
            base_task: base_task.clone(),
            template_base: template_base.clone(),
            aliases,
            fields: keys.into_iter().filter(|k| !is_doc_field(k)).collect(),
        });
        algo_nodes.entry(algorithm).or_default().push(name.clone());
        action_nodes.entry(action).or_default().push(name.clone());
    }
    node_rows.sort_by(|a, b| a.node.cmp(&b.node));

    let algorithms: Vec<ClassRow> = algo_nodes
        .iter()
        .map(|(name, nodes)| {
            let (status, note) = algorithm_status(name);
            ClassRow {
                name: name.clone(),
                count: nodes.len(),
                status: status.to_string(),
                note: note.to_string(),
                nodes: nodes.clone(),
            }
        })
        .collect();
    let actions: Vec<ClassRow> = action_nodes
        .iter()
        .map(|(name, nodes)| {
            let (status, note) = action_status(name);
            ClassRow {
                name: name.clone(),
                count: nodes.len(),
                status: status.to_string(),
                note: note.to_string(),
                nodes: nodes.clone(),
            }
        })
        .collect();
    let fields: Vec<ClassRow> = field_nodes
        .iter()
        .map(|(name, nodes)| {
            let (status, note) =
                field_status(name).unwrap_or(("unclassified", "未归类：需要更新分类表"));
            ClassRow {
                name: name.clone(),
                count: nodes.len(),
                status: status.to_string(),
                note: note.to_string(),
                nodes: nodes.clone(),
            }
        })
        .collect();
    let documentation_fields: Vec<ClassRow> = doc_nodes
        .iter()
        .map(|(name, nodes)| ClassRow {
            name: name.clone(),
            count: nodes.len(),
            status: "documentation_ignored".to_string(),
            note: "注释/文档字段，MAA 运行时忽略，不参与识别或动作".to_string(),
            nodes: nodes.clone(),
        })
        .collect();

    let decisions = build_decisions(&all_nodes, &fields);
    let dynamic_expressions: Vec<String> = scanner.dynamic_expressions.iter().cloned().collect();
    let unresolved: Vec<String> = scanner.unresolved.iter().cloned().collect();
    let unclassified_fields: Vec<String> = unclassified.into_iter().collect();

    let mut algo_counts = BTreeMap::new();
    for r in &algorithms {
        algo_counts.insert(r.name.clone(), r.count);
    }
    let mut action_counts = BTreeMap::new();
    for r in &actions {
        action_counts.insert(r.name.clone(), r.count);
    }
    let mut field_counts = BTreeMap::new();
    for r in &fields {
        field_counts.insert(r.name.clone(), r.count);
    }

    let summary = Summary {
        alias_count: scanner.visited_aliases.len(),
        executable_raw_nodes: scanner.executable.len(),
        inherited_base_nodes: scanner.inherited.len(),
        scanned_raw_nodes: all_nodes.len(),
        edge_count: scanner.edges.len(),
        unresolved_count: unresolved.len(),
        unclassified_field_count: unclassified_fields.len(),
        dynamic_expression_count: dynamic_expressions.len(),
        algorithms: algo_counts,
        actions: action_counts,
        fields: field_counts,
    };

    Ok(StartupCoverageReport {
        schema_version: 1,
        start: start.to_string(),
        client_variant: variant.as_str().to_string(),
        resource_commit,
        entry_tasks,
        summary,
        algorithms,
        actions,
        fields,
        documentation_fields,
        decisions,
        dynamic_expressions,
        unresolved,
        unclassified_fields,
        nodes: node_rows,
        edges: scanner.edges,
    })
}

struct Scanner<'a> {
    nodes: &'a BTreeMap<String, TaskNode>,
    memo: HashMap<String, Option<Lists>>,
    visiting: HashSet<String>,
    visited_aliases: BTreeSet<String>,
    unresolved: BTreeSet<String>,
    dynamic_expressions: BTreeSet<String>,
    edges: Vec<Edge>,
    executable: BTreeSet<String>,
    inherited: BTreeSet<String>,
    aliases: BTreeMap<String, BTreeSet<String>>,
    expanded_memo: HashMap<(String, String), Vec<String>>,
    expanding_fields: HashSet<(String, String)>,
}

impl<'a> Scanner<'a> {
    fn new(nodes: &'a BTreeMap<String, TaskNode>) -> Self {
        Self {
            nodes,
            memo: HashMap::new(),
            visiting: HashSet::new(),
            visited_aliases: BTreeSet::new(),
            unresolved: BTreeSet::new(),
            dynamic_expressions: BTreeSet::new(),
            edges: Vec::new(),
            executable: BTreeSet::new(),
            inherited: BTreeSet::new(),
            aliases: BTreeMap::new(),
            expanded_memo: HashMap::new(),
            expanding_fields: HashSet::new(),
        }
    }

    fn run(&mut self, entries: &[String]) {
        let mut queue: VecDeque<String> = entries.iter().cloned().collect();
        while let Some(name) = queue.pop_front() {
            if name == "Stop" {
                continue;
            }
            if self.visited_aliases.contains(&name) {
                continue;
            }
            if !self.resolvable(&name) {
                self.unresolved.insert(name);
                continue;
            }
            self.visited_aliases.insert(name.clone());
            if let Some(raw_id) = self.resolve_raw_id(&name) {
                if raw_id != "Stop" && self.nodes.contains_key(&raw_id) {
                    self.executable.insert(raw_id.clone());
                    if raw_id != name {
                        self.aliases
                            .entry(raw_id.clone())
                            .or_default()
                            .insert(name.clone());
                    }
                    self.collect_inherited(&raw_id);
                }
            }
            for field in SCAN_FIELDS {
                let targets = self.expand_field(&name, field);
                for target in targets {
                    self.edges.push(Edge {
                        from: name.clone(),
                        field: field.to_string(),
                        to: target.clone(),
                    });
                    if !self.visited_aliases.contains(&target) {
                        queue.push_back(target);
                    }
                }
            }
        }
    }

    /// Maps `A@B@C` (implicit template chain) to the raw node that actually carries the JSON.
    fn resolve_raw_id(&self, name: &str) -> Option<String> {
        let mut cur = name.to_string();
        let mut guard = 0usize;
        while guard < 32 {
            guard += 1;
            if self.nodes.contains_key(&cur) {
                return Some(cur);
            }
            if let Some((_, base)) = self.find_template_base(&cur) {
                cur = base;
                continue;
            }
            if let Some((_, base)) = cur.rsplit_once('@') {
                cur = base.to_string();
                continue;
            }
            return None;
        }
        None
    }

    fn collect_inherited(&mut self, raw_id: &str) {
        let mut stack: Vec<String> = Vec::new();
        if let Some(node) = self.nodes.get(raw_id) {
            if let Some(bt) = node.base_task.as_deref() {
                if !bt.is_empty() && bt != "#none" && bt != raw_id {
                    stack.push(bt.to_string());
                }
            }
        }
        if let Some((_, base)) = self.find_template_base(raw_id) {
            stack.push(base);
        }
        while let Some(n) = stack.pop() {
            if n == "Stop" {
                continue;
            }
            let raw = if self.nodes.contains_key(&n) {
                n.clone()
            } else if let Some(resolved) = self.resolve_raw_id(&n) {
                if resolved == "Stop" || !self.nodes.contains_key(&resolved) {
                    continue;
                }
                if resolved != n {
                    self.aliases
                        .entry(resolved.clone())
                        .or_default()
                        .insert(n.clone());
                }
                resolved
            } else {
                self.unresolved.insert(n);
                continue;
            };
            if self.executable.contains(&raw) || self.inherited.contains(&raw) {
                continue;
            }
            self.inherited.insert(raw.clone());
            if let Some(node) = self.nodes.get(&raw) {
                if let Some(bt) = node.base_task.as_deref() {
                    if !bt.is_empty() && bt != "#none" && bt != raw {
                        stack.push(bt.to_string());
                    }
                }
            }
            if let Some((_, base)) = self.find_template_base(&raw) {
                stack.push(base);
            }
        }
    }

    fn resolvable(&self, name: &str) -> bool {
        self.resolvable_depth(name, 0)
    }

    fn resolvable_depth(&self, name: &str, depth: usize) -> bool {
        if name == "Stop" || self.nodes.contains_key(name) {
            return true;
        }
        if depth > 24 {
            return false;
        }
        self.find_template_base_depth(name, depth + 1).is_some()
    }

    /// First `@` whose suffix is a generatable base task (upstream order: left to right).
    fn find_template_base(&self, name: &str) -> Option<(usize, String)> {
        self.find_template_base_depth(name, 0)
    }

    fn find_template_base_depth(&self, name: &str, depth: usize) -> Option<(usize, String)> {
        if depth > 24 {
            return None;
        }
        for (p, _) in name.match_indices('@') {
            let suffix = &name[p + 1..];
            if suffix.is_empty() {
                continue;
            }
            let ok = self.nodes.contains_key(suffix)
                || self.find_template_base_depth(suffix, depth + 1).is_some();
            if ok {
                return Some((p, suffix.to_string()));
            }
        }
        None
    }

    fn effective_lists_inner(&mut self, name: &str) -> (Option<Lists>, bool) {
        if let Some(hit) = self.memo.get(name) {
            return (hit.clone(), false);
        }
        if !self.visiting.insert(name.to_string()) {
            return (None, true);
        }
        let (result, hit_cycle) = self.compute_effective_lists(name);
        self.visiting.remove(name);
        if !hit_cycle {
            self.memo.insert(name.to_string(), result.clone());
        }
        (result, hit_cycle)
    }

    fn compute_effective_lists(&mut self, name: &str) -> (Option<Lists>, bool) {
        if let Some(node) = self.nodes.get(name).cloned() {
            let direct = node_lists(&node);
            let base_bt = node
                .base_task
                .clone()
                .filter(|b| !b.is_empty() && b != "#none");
            if let Some(bt) = base_bt {
                let (base, hit_cycle) = self.effective_lists_inner(&bt);
                if base.is_none() && !hit_cycle && !self.resolvable(&bt) {
                    self.unresolved.insert(bt);
                }
                let base = base.unwrap_or_default();
                return (
                    Some(merge_direct_over_base(&direct, &node, &base)),
                    hit_cycle,
                );
            }
            if let Some((p, base_name)) = self.find_template_base(name) {
                let (base, hit_cycle) = self.effective_lists_inner(&base_name);
                let base = base.unwrap_or_default();
                let prefix = name[..p].to_string();
                return (
                    Some(merge_template_over_base(&direct, &node, &base, &prefix)),
                    hit_cycle,
                );
            }
            return (Some(direct), false);
        }
        // Implicit template task `B@A` (not defined in JSON).
        let Some((p, base_name)) = self.find_template_base(name) else {
            return (None, false);
        };
        let (base, hit_cycle) = self.effective_lists_inner(&base_name);
        let Some(base) = base else {
            return (None, hit_cycle);
        };
        let prefix = name[..p].to_string();
        (Some(prefix_lists(&base, &prefix)), hit_cycle)
    }

    fn expand_field(&mut self, task: &str, field: &str) -> Vec<String> {
        self.expand_field_inner(task, field).0
    }

    fn expand_field_inner(&mut self, task: &str, field: &str) -> (Vec<String>, bool) {
        let key = (task.to_string(), field.to_string());
        if let Some(hit) = self.expanded_memo.get(&key) {
            return (hit.clone(), false);
        }
        // A `Foo#next` entry inside Foo's own next list (or a cycle across nodes)
        // would otherwise recurse without bound. Break the cycle conservatively without
        // poisoning the memo cache with an incomplete intermediate expansion.
        if !self.expanding_fields.insert(key.clone()) {
            return (Vec::new(), true);
        }
        let (lists, mut hit_cycle) = self.effective_lists_inner(task);
        let Some(lists) = lists else {
            self.expanding_fields.remove(&key);
            return (Vec::new(), hit_cycle);
        };
        let entries = lists.field(field).clone();
        let mut out = Vec::new();
        for entry in &entries {
            let (expanded, child_cycle) = self.expand_expr_inner(entry.trim(), task);
            hit_cycle |= child_cycle;
            out.extend(expanded);
        }
        self.expanding_fields.remove(&key);
        if !hit_cycle {
            self.expanded_memo.insert(key, out.clone());
        }
        (out, hit_cycle)
    }

    fn expand_expr_inner(&mut self, expr: &str, owner: &str) -> (Vec<String>, bool) {
        if expr.is_empty() || expr == "Stop" || expr == "#none" {
            return (Vec::new(), false);
        }
        if expr == "#self" {
            return if self.resolvable(owner) {
                (vec![owner.to_string()], false)
            } else {
                (Vec::new(), false)
            };
        }
        if expr == "#back" || expr == "#next" {
            return (Vec::new(), false);
        }
        if !expr
            .chars()
            .any(|c| matches!(c, '(' | ')' | '+' | '*' | '^' | ' ' | '\t'))
        {
            return self.expand_atom_inner(expr, owner);
        }
        // Expression path: static over-approximation = union of every task operand,
        // scoping `Prefix@(...)` strictly to its matching parentheses and ignoring
        // integer multipliers such as `*10`.
        self.dynamic_expressions.insert(expr.to_string());
        let mut out = Vec::new();
        let mut hit_cycle = false;
        let mut prefix_stack: Vec<Option<String>> = Vec::new();
        let mut cur = String::new();

        let flush = |this: &mut Self,
                     token: &mut String,
                     stack: &[Option<String>],
                     out: &mut Vec<String>,
                     hit_cycle: &mut bool| {
            let tok = token.trim();
            if !tok.is_empty()
                && !matches!(tok, "#none" | "#back" | "#self" | "#next" | "Stop")
                && !tok.chars().all(|c| c.is_ascii_digit())
            {
                let mut atom = tok.to_string();
                for p in stack.iter().rev().flatten() {
                    atom = format!("{p}{atom}");
                }
                let (expanded, child_cycle) = this.expand_atom_inner(&atom, owner);
                *hit_cycle |= child_cycle;
                out.extend(expanded);
            }
            token.clear();
        };

        for ch in expr.chars() {
            match ch {
                '(' => {
                    let trimmed = cur.trim();
                    if let Some(head) = trimmed.strip_suffix('@') {
                        if !head.is_empty()
                            && head
                                .chars()
                                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '@'))
                        {
                            prefix_stack.push(Some(format!("{head}@")));
                            cur.clear();
                            continue;
                        }
                    }
                    flush(self, &mut cur, &prefix_stack, &mut out, &mut hit_cycle);
                    prefix_stack.push(None);
                }
                ')' => {
                    flush(self, &mut cur, &prefix_stack, &mut out, &mut hit_cycle);
                    prefix_stack.pop();
                }
                '+' | '*' | '^' | ' ' | '\t' | '\r' | '\n' => {
                    flush(self, &mut cur, &prefix_stack, &mut out, &mut hit_cycle);
                }
                _ => cur.push(ch),
            }
        }
        flush(self, &mut cur, &prefix_stack, &mut out, &mut hit_cycle);
        (out, hit_cycle)
    }

    fn expand_atom_inner(&mut self, atom: &str, owner: &str) -> (Vec<String>, bool) {
        let atom = atom.trim();
        if atom.is_empty() || atom == "Stop" || atom == "#none" {
            return (Vec::new(), false);
        }
        if let Some((pre, suf)) = atom.rsplit_once('#') {
            match suf {
                "self" => {
                    return if self.resolvable(owner) {
                        (vec![owner.to_string()], false)
                    } else {
                        (Vec::new(), false)
                    };
                }
                "back" => {
                    return if !pre.is_empty() && self.resolvable(pre) {
                        (vec![pre.to_string()], false)
                    } else {
                        (Vec::new(), false)
                    };
                }
                _ if LIST_FIELDS.contains(&suf) => {
                    if pre.is_empty() {
                        return (Vec::new(), false);
                    }
                    if !self.resolvable(pre) {
                        self.unresolved.insert(atom.to_string());
                        return (Vec::new(), false);
                    }
                    return self.expand_field_inner(pre, suf);
                }
                _ => {
                    self.unresolved.insert(atom.to_string());
                    return (Vec::new(), false);
                }
            }
        }
        if self.resolvable(atom) {
            (vec![atom.to_string()], false)
        } else {
            self.unresolved.insert(atom.to_string());
            (Vec::new(), false)
        }
    }

    fn resolve_attr(&self, name: &str, attr: &str, default: &str) -> String {
        let mut cur = name.to_string();
        let mut seen: HashSet<String> = HashSet::new();
        for _ in 0..64 {
            if !seen.insert(cur.clone()) {
                break;
            }
            if let Some(node) = self.nodes.get(&cur) {
                if let Some(v) = attr_of(node, attr) {
                    return v;
                }
                if let Some(bt) = node.base_task.as_deref() {
                    if !bt.is_empty() && bt != "#none" {
                        cur = bt.to_string();
                        continue;
                    }
                }
            }
            if let Some((_, base)) = self.find_template_base(&cur) {
                cur = base;
                continue;
            }
            if let Some((_, base)) = cur.rsplit_once('@') {
                if self.nodes.contains_key(base) {
                    cur = base.to_string();
                    continue;
                }
            }
            break;
        }
        default.to_string()
    }
}

fn attr_of(node: &TaskNode, attr: &str) -> Option<String> {
    match attr {
        "algorithm" => node.algorithm.clone(),
        "action" => node.action.clone(),
        _ => None,
    }
}

fn node_lists(node: &TaskNode) -> Lists {
    Lists {
        next: node.next.clone(),
        sub: node.sub.clone(),
        exceeded_next: node.exceeded_next.clone(),
        on_error_next: node.on_error_next.clone(),
        reduce_other_times: node.reduce_other_times.clone(),
    }
}

fn has_explicit_list(node: &TaskNode, field: &str) -> bool {
    !node_lists(node).field(field).is_empty()
}

fn prefix_entry(prefix: &str, entry: &str) -> String {
    let prefix = prefix.strip_suffix('@').unwrap_or(prefix);
    if prefix.is_empty() {
        return entry.to_string();
    }
    // Mirror upstream `append_prefix`: if any `@`-separated prefix segment already
    // equals this prefix, keep the entry unchanged. Without this, a template such
    // as `Recruit@RecruitBegin` re-prefixes entries already qualified with
    // `Recruit@...` and the closure grows without bound.
    let mut has_same_prefix = false;
    let mut l = 0usize;
    while let Some(rel) = entry[l..].find('@') {
        let r = l + rel;
        if &entry[l..r] == prefix {
            has_same_prefix = true;
            break;
        }
        l = r + 1;
    }
    if has_same_prefix {
        entry.to_string()
    } else if entry.starts_with('#') {
        format!("{prefix}{entry}")
    } else {
        format!("{prefix}@{entry}")
    }
}

fn prefix_lists(base: &Lists, prefix: &str) -> Lists {
    let map = |v: &Vec<String>| -> Vec<String> {
        v.iter().map(|e| prefix_entry(prefix, e.as_str())).collect()
    };
    Lists {
        next: map(&base.next),
        sub: map(&base.sub),
        exceeded_next: map(&base.exceeded_next),
        on_error_next: map(&base.on_error_next),
        reduce_other_times: map(&base.reduce_other_times),
    }
}

fn merge_direct_over_base(direct: &Lists, node: &TaskNode, base: &Lists) -> Lists {
    let mut out = base.clone();
    for field in LIST_FIELDS {
        if has_explicit_list(node, field) {
            *out.field_mut(field) = direct.field(field).clone();
        }
    }
    out
}

fn merge_template_over_base(direct: &Lists, node: &TaskNode, base: &Lists, prefix: &str) -> Lists {
    let prefixed = prefix_lists(base, prefix);
    let mut out = prefixed;
    for field in LIST_FIELDS {
        if has_explicit_list(node, field) {
            *out.field_mut(field) = direct.field(field).clone();
        }
    }
    out
}

fn present_field_keys(node: &TaskNode) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |cond: bool, key: &str| {
        if cond {
            out.push(key.to_string());
        }
    };
    push(node.algorithm.is_some(), "algorithm");
    push(node.action.is_some(), "action");
    push(!node.next.is_empty(), "next");
    push(!node.sub.is_empty(), "sub");
    push(node.sub_error_ignored.is_some(), "subErrorIgnored");
    push(node.base_task.is_some(), "baseTask");
    push(node.max_times.is_some(), "maxTimes");
    push(!node.exceeded_next.is_empty(), "exceededNext");
    push(!node.on_error_next.is_empty(), "onErrorNext");
    push(node.pre_delay.is_some(), "preDelay");
    push(node.post_delay.is_some(), "postDelay");
    push(node.timeout.is_some(), "timeout");
    push(node.roi.is_some(), "roi");
    push(node.rect_move.is_some(), "rectMove");
    push(!node.reduce_other_times.is_empty(), "reduceOtherTimes");
    push(node.specific_rect.is_some(), "specificRect");
    push(!node.special_params.is_empty(), "specialParams");
    push(
        node.high_resolution_swipe_fix.is_some(),
        "highResolutionSwipeFix",
    );
    push(node.cache.is_some(), "cache");
    push(node.template.is_some(), "template");
    push(node.templ_threshold.is_some(), "templThreshold");
    push(node.mask_range.is_some(), "maskRange");
    push(node.color_scales.is_some(), "colorScales");
    push(node.color_with_close.is_some(), "colorWithClose");
    push(node.pure_color.is_some(), "pureColor");
    push(node.nms_distance.is_some(), "nmsDistance");
    push(node.method.is_some(), "method");
    push(node.text.is_some(), "text");
    push(node.ocr_replace.is_some(), "ocrReplace");
    push(node.full_match.is_some(), "fullMatch");
    push(node.replace_full.is_some(), "replaceFull");
    push(node.is_ascii.is_some(), "isAscii");
    push(node.order_by.is_some(), "orderBy");
    push(node.without_det.is_some(), "withoutDet");
    push(node.use_raw.is_some(), "useRaw");
    push(node.bin_threshold.is_some(), "binThreshold");
    push(node.input_text.is_some(), "inputText");
    push(node.count.is_some(), "count");
    push(node.ratio.is_some(), "ratio");
    push(node.detector.is_some(), "detector");
    for key in node.extra.keys() {
        out.push(key.clone());
    }
    out.sort();
    out.dedup();
    out
}

pub fn is_doc_field(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if lower == "doc"
        || lower == "docs"
        || lower.contains("_doc")
        || key.ends_with("Doc")
        || key.ends_with("Docs")
    {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("doc") {
        if rest == "s" {
            return true;
        }
        return !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
    }
    false
}

fn algorithm_status(name: &str) -> (&'static str, &'static str) {
    match name {
        "MatchTemplate" => (
            "supported_m0",
            "M0 引擎已实现 Ccoeff 模板匹配；方法/掩码等字段级能力见字段归类",
        ),
        "OcrDetect" => (
            "supported_m0",
            "M0 引擎已实现 PP-OCRv6 行识别 + 文本包含匹配；fullMatch 等字段级能力见字段归类",
        ),
        "JustReturn" => ("supported_m0", "M0 引擎已实现，无条件命中"),
        "FeatureMatch" => (
            "decision_required",
            "闭包出现 FeatureMatch：M1-A 是否实现需单列决策，不允许静默跳过",
        ),
        _ => ("unclassified", "未知算法：需要更新分类表"),
    }
}

fn action_status(name: &str) -> (&'static str, &'static str) {
    match name {
        "ClickSelf" => ("supported_m0", "点击识别结果矩形中心"),
        "ClickRect" => ("supported_m0", "点击 specificRect 中心"),
        "DoNothing" => ("supported_m0", "不产生设备动作"),
        "Stop" => ("supported_m0", "结束任务链"),
        "Swipe" => (
            "needs_m1_impl",
            "闭包内仅 SwitchTheme@SwipeToLightTheme；A3 需用 rectMove + specialParams 实现滑动，另需字段 highResolutionSwipeFix；未实现前必须显式 unsupported_action，不可静默",
        ),
        "StartApp" | "StartGame" | "ExitGame" => (
            "decision_required",
            "冷启动/重启客户端能力，属于 StartUpTask 外层 StartGameTaskPlugin，不在 M1-A 范围",
        ),
        _ => ("unclassified", "未知动作：需要更新分类表"),
    }
}

fn field_status(key: &str) -> Option<(&'static str, &'static str)> {
    let row = match key {
        "algorithm" => ("supported_m0", "识别算法选择"),
        "action" => ("supported_m0", "命中后的动作选择"),
        "next" => ("supported_m0", "命中后候选列表；M0 已支持基础解析（动态/模板展开受限，A3 补齐完整语义）"),
        "sub" => ("needs_m1_impl", "子任务链：M0 仅把 sub 追加到 next，未完整实现 subErrorIgnored/子链失败语义"),
        "subErrorIgnored" => ("needs_m1_impl", "子任务失败是否忽略"),
        "preDelay" => ("supported_m0", "识别前延迟"),
        "postDelay" => ("supported_m0", "动作后延迟；注意上游 StartUpTask 对全链 task_delay x2 属外层配置，A3 需纳入"),
        "maxTimes" => ("supported_m0", "节点最多尝试次数"),
        "exceededNext" => ("supported_m0", "超过 maxTimes 后的跳转列表；A3 需覆盖 #next/#back 展开"),
        "onErrorNext" => ("supported_m0", "超时后的跳转列表；A3 需覆盖 #next/#back 展开"),
        "timeout" => ("supported_m0", "节点超时"),
        "roi" => ("supported_m0", "识别 ROI（基准 1280x720，按实际帧缩放）"),
        "rectMove" => ("needs_m1_impl", "Swipe 终点矩形偏移（SwitchTheme@SwipeToLightTheme）"),
        "specificRect" => ("supported_m0", "ClickRect/Swipe 使用的具体矩形"),
        "specialParams" => ("needs_m1_impl", "动作附加参数；StartUp 闭包内为 Swipe duration（SwitchTheme@SwipeToLightTheme）"),
        "highResolutionSwipeFix" => ("needs_m1_impl", "高分滑动修正"),
        "cache" => ("needs_m1_impl", "识别结果复用；M1-A 可先显式不支持（不得静默忽略）"),
        "template" => ("supported_m0", "模板文件名（支持单值/数组）"),
        "templThreshold" => ("supported_m0", "模板阈值（支持单值/与 template 等长数组）"),
        "maskRange" => ("needs_m1_impl", "模板匹配灰度掩码 [lo,hi]；影响 GameStart / PRTS1 / StartWithSanity，A3 必做"),
        "colorScales" => ("needs_m1_impl", "颜色计数匹配参数（PrtsStillLoading / SwitchTheme@ConfirmThemeChange）"),
        "colorWithClose" => ("needs_m1_impl", "颜色匹配闭运算参数（SwitchTheme@ConfirmThemeChange）"),
        "pureColor" => ("needs_m1_impl", "纯色匹配参数"),
        "nmsDistance" => ("needs_m1_impl", "多结果 NMS 距离"),
        "method" => ("needs_m1_impl", "模板匹配方法（如 HSVCount/RGBCount）；M0 固定 Ccoeff，A3 需实现或运行期显式 unsupported_feature"),
        "text" => ("supported_m0", "OcrDetect 期望文本列表"),
        "ocrReplace" => ("needs_m1_impl", "OCR 文本正则替换"),
        "fullMatch" => ("needs_m1_impl", "整行精确匹配（StartToWakeUpOCR 使用；M0 仅 contains）"),
        "replaceFull" => ("needs_m1_impl", "替换后再全文匹配"),
        "isAscii" => ("needs_m1_impl", "ASCII 限定识别"),
        "orderBy" => ("needs_m1_impl", "OCR 多结果排序"),
        "withoutDet" => ("needs_m1_impl", "跳过检测仅识别"),
        "useRaw" => ("needs_m1_impl", "原始识别结果"),
        "binThreshold" => ("needs_m1_impl", "二值化阈值"),
        "inputText" => ("needs_m1_impl", "Input 动作文本"),
        "count" => ("needs_m1_impl", "颜色/特征计数"),
        "ratio" => ("needs_m1_impl", "匹配比例阈值"),
        "detector" => ("needs_m1_impl", "检测器选择"),
        "baseTask" => (
            "needs_m1_impl",
            "闭包内 19 个派生节点；M0 仅支持 algorithm/template/action 继承，A3 需完整字段/列表继承（含 #none、列表前缀）",
        ),
        "reduceOtherTimes" => (
            "needs_m1_impl",
            "跨节点次数削减（含 `ClickCornerAfterPRTS*10`、`(ClickCorner+WaitAfterPRTS+StartUpThemes)*10` 等表达式），A3 需计数器表 + 表达式求值",
        ),
        _ => return None,
    };
    Some(row)
}

fn build_decisions(all_nodes: &BTreeSet<String>, fields: &[ClassRow]) -> Vec<Decision> {
    let pick = |prefixes: &[&str]| -> Vec<String> {
        all_nodes
            .iter()
            .filter(|n| !n.starts_with("SwitchTheme@") && prefixes.iter().any(|p| n.starts_with(p)))
            .cloned()
            .collect()
    };

    let mut decisions = Vec::new();

    decisions.push(Decision {
        id: "D1".to_string(),
        topic: "冷启动 App（start_game_enabled / StartGameTaskPlugin）".to_string(),
        scope: "closure_external".to_string(),
        evidence: vec![
            "上游 StartUpTask.cpp：m_start_game_task_ptr = StartGameTaskPlugin；仅当 params.start_game_enabled=true 时启用；run() 开始先执行 m_start_game_task_ptr.run()".to_string(),
            "登录未通过时进入 MaxRestartAttempts 循环调用 restart_game() 并 sleep(3000)".to_string(),
            "上述插件/重启循环不在 ProcessTask 资源图内，因此不在本次静态闭包".to_string(),
        ],
        decision_required: "M1-A 默认只支持“客户端已启动并停在开始唤醒界面”。start_game_enabled=true 时应显式返回 unsupported_capability/InvalidParams，还是允许忽略该参数？".to_string(),
        recommendation: "M1-A：显式拒绝 start_game_enabled=true（unsupported_capability 错误，context 注明 cold_start_out_of_scope），不静默忽略；冷启动/重试循环留到 M1-B 或 M2 单列任务。".to_string(),
        status: "open_for_confirmation".to_string(),
    });

    decisions.push(Decision {
        id: "D2".to_string(),
        topic: "账号切换（account_name / AccountSwitchTask）".to_string(),
        scope: "closure_external".to_string(),
        evidence: vec![
            "上游 StartUpTask.cpp：m_account_switch_task_ptr = AccountSwitchTask；当 params.account_name 非空时启用，先切号再跑 m_start_up_task_ptr".to_string(),
            "StartUpParams 当前字段：client_type / start_game_enabled / extra（account_name 落在 extra）".to_string(),
        ],
        decision_required: "M1-A 是否明确拒绝 account_name 非空请求？".to_string(),
        recommendation: "M1-A 显式拒绝 account_name（unsupported_capability），避免误走默认账号流程；M1-B 再评估账密/切号依赖。".to_string(),
        status: "open_for_confirmation".to_string(),
    });

    let login_nodes: Vec<String> = {
        let mut v = pick(&["StartLoginBServer", "StartToWakeUpOCR"]);
        v.sort();
        v
    };
    let announcement_nodes: Vec<String> = {
        let mut v = pick(&[
            "CloseAnno",
            "TodaysSupplies",
            "NotDownloadVoice",
            "BiliBiliNoMorePrompts",
            "LeidianGoogleFrameworkConfirm",
        ]);
        v.sort();
        v
    };
    let update_nodes: Vec<String> = {
        let mut v = pick(&["GameStartCheckResourceOCR", "GameStartUpdateOCR"]);
        v.sort();
        v
    };
    let offline_nodes: Vec<String> = {
        let mut v = pick(&[
            "OfflineConfirm",
            "OfflineConfirmAfterBattle",
            "OfflineConfirmImpl",
            "StartUp@OfflineConfirm",
        ]);
        v.sort();
        v
    };
    let theme_nodes: Vec<String> = all_nodes
        .iter()
        .filter(|n| n.starts_with("SwitchTheme@"))
        .cloned()
        .collect();
    let action_nodes: Vec<String> = pick(&[
        "StartButton",
        "UseMedicine",
        "UseStone",
        "NoStone",
        "StoneConfirm",
        "StageSNReturnFlag",
        "SR-TarotClose",
        "Annihilation",
        "FightMissionFailed",
        "EndOfAction",
        "ClickCorner",
        "PRTS",
        "Prts",
        "BattleStartPre",
        "CheckLevelUp",
        "AbandonAction",
        "CloseStonePage",
        "WaitAfterPRTS",
    ]);

    decisions.push(Decision {
        id: "D3".to_string(),
        topic: "登录弹窗 / 公告与活动弹层 / 更新提示 / 掉线确认（资源闭包内，需确认范围）".to_string(),
        scope: "closure_internal".to_string(),
        evidence: vec![
            format!("入口 StartUpThemes.next 直接包含这些节点（经 StartUp@StartUpThemes#next 前缀展开）：登录={login_nodes:?}"),
            format!("公告/活动/模拟器提示={announcement_nodes:?}"),
            format!("资源完整性/更新={update_nodes:?}"),
            format!("掉线确认/重连={offline_nodes:?}"),
            format!("主题切换（SwitchTheme@*）={theme_nodes:?}"),
            "以上节点除 `SwitchTheme@SwipeToLightTheme`（Swipe，见 D5）外均为通用 MatchTemplate/OcrDetect + ClickSelf/ClickRect/DoNothing，无需新增专用算法；但“登录失败后重启客户端”“公告内容语义处理”不在闭包内".to_string(),
        ],
        decision_required: "M1-A3 是否按上游资源原样支持这些 StartUp 闭包内节点（推荐），还是将登录/公告/更新/掉线弹窗列为本阶段 unsupported 并要求验收截图无这些遮挡？".to_string(),
        recommendation: "建议按资源原样支持（否则从“开始唤醒”或弹窗遮挡态无法到达主界面）；仅实现通用识别/点击语义，不扩大到公告解析、账密登录、重启客户端。".to_string(),
        status: "open_for_confirmation".to_string(),
    });

    if !action_nodes.is_empty() {
        decisions.push(Decision {
            id: "D4".to_string(),
            topic: "PRTS/ClickCorner 分支静态可达的开始行动/结算相关节点".to_string(),
            scope: "closure_internal".to_string(),
            evidence: vec![
                "路径：StartUpBegin.next → StartUp@PRTS#next → EndOfAction.next → ClickCorner.next（含 PreStartCheck/StartButton2 等）→ StartButton1/2、UseMedicine、UseStone、NoStone、StoneConfirm、Annihilation*、FightMissionFailed 等".to_string(),
                format!("闭包内命中节点（{} 个）：{action_nodes:?}", action_nodes.len()),
                "它们由通用算法/字段表达；上游 StartUp 仅按此链滑动/点击，不会调度 Fight 任务".to_string(),
            ],
            decision_required: "确认 M1-A 只实现闭包内节点语义，不因此开启任何 Fight/Recruit 等任务类型；若模拟器在开始唤醒界面流程中进入这些节点，按资源执行，不额外扩展任务范围。".to_string(),
            recommendation: "按闭包原样保留并纳入 A3 覆盖；不新增 Fight 等任务入口，M1-A 验收仍只跑 StartUp。".to_string(),
            status: "open_for_confirmation".to_string(),
        });
    }

    let special_fields: Vec<String> = fields
        .iter()
        .filter(|f| f.status == "needs_m1_impl")
        .map(|f| format!("{}={}", f.name, f.count))
        .collect();
    let has_swipe = all_nodes
        .iter()
        .any(|n| n == "SwitchTheme@SwipeToLightTheme");
    decisions.push(Decision {
        id: "D5".to_string(),
        topic: "A3 字段/动作实现优先级（含 Swipe、maskRange、fullMatch、method=HSVCount、reduceOtherTimes）".to_string(),
        scope: "closure_internal".to_string(),
        evidence: vec![
            format!("needs_m1_impl 字段：{}", special_fields.join(", ")),
            format!("needs_m1_impl 动作：Swipe（节点 SwitchTheme@SwipeToLightTheme 存在={has_swipe}）"),
            "其中 StartToWakeUpOCR.fullMatch、GameStart.maskRange、GameStart.reduceOtherTimes 直接影响最常见启动路径；PrtsStillLoading/SwitchTheme@ConfirmThemeChange 的 HSVCount/RGBCount 依赖颜色计数实现".to_string(),
        ],
        decision_required: "确认 A3 是否按“P0: baseTask/fullMatch/maskRange/reduceOtherTimes/#next/表达式 → P1: Swipe+rectMove+specialParams → P2: method=HSVCount/RGBCount+colorScales/colorWithClose”推进；P2 未完成前运行到相关节点必须显式 unsupported_feature。".to_string(),
        recommendation: "按上述 P0→P1→P2 实现；任何尚未实现的字段/动作在 Trace 中返回显式 unsupported_* reason，不得静默降级为 Ccoeff/contains/DoNothing。".to_string(),
        status: "open_for_confirmation".to_string(),
    });

    decisions
}

pub fn render_markdown(report: &StartupCoverageReport) -> String {
    let mut md = String::new();
    md.push_str("# StartUp 闭包覆盖扫描（M1-A0）\n\n");
    md.push_str("> 由 `cargo run -p xtask -- startup-coverage --out docs/acceptance/startup-coverage.md` 生成，请勿手改；`--check` 用于 CI/本地复现校验。\n\n");
    md.push_str("## 扫描口径\n\n");
    md.push_str(&format!(
        "- 起点：`{}`（client variant `{}`，资源 commit `{}`）。\n",
        report.start,
        report.client_variant,
        report.resource_commit.as_deref().unwrap_or("unknown")
    ));
    md.push_str(&format!(
        "- 入口任务列表（取自上游 `StartUpTask.cpp` 的 ProcessTask 参数）：{}。\n",
        report
            .entry_tasks
            .iter()
            .map(|t| format!("`{t}`"))
            .collect::<Vec<_>>()
            .join("、")
    ));
    md.push_str("- 闭包边字段：`next` / `sub` / `exceededNext` / `onErrorNext`（`reduceOtherTimes` 只做字段归类，不当作可达边）。\n");
    md.push_str("- 语义：`#next/#sub/...` 展开目标任务的对应列表；`#self` 指当前任务；`#back` 无前缀时是调用栈回返（静态跳过）；`B@A` 隐式模板继承基任务字段，任务列表项按上游规则加 `B@` 前缀（`#` 开头加 `B` 前缀）；显式模板任务/`baseTask` 派生任务保留原名并一并统计其继承基任务；`+`/`^`/`*`/`()` 表达式按静态 over-approx（所有操作数并集），不会静默跳过。\n");
    md.push_str("- 不包含（闭包外，见决策节）：`StartGameTaskPlugin`（冷启动/重启）、`AccountSwitchTask`（切号）、登录失败重启循环。\n");
    md.push_str("- 隐式模板别名归一化到基任务原始节点，别名列表记录在节点表；闭包内所有算法、动作、语义字段都必须落入分类表，出现未归类项命令非零退出。\n\n");

    md.push_str("## 汇总\n\n");
    md.push_str(&format!(
        "- 别名访问 {} 个；唯一可执行原始节点 {} 个；继承基任务 {} 个；合计扫描原始节点 {} 个；静态边 {} 条。\n",
        report.summary.alias_count,
        report.summary.executable_raw_nodes,
        report.summary.inherited_base_nodes,
        report.summary.scanned_raw_nodes,
        report.summary.edge_count
    ));
    md.push_str(&format!(
        "- 未解析引用 {} 个；未归类字段 {} 个；表达式 over-approx {} 处。\n",
        report.summary.unresolved_count,
        report.summary.unclassified_field_count,
        report.summary.dynamic_expression_count
    ));
    md.push_str(&format!(
        "- 算法分布：{}。\n",
        report
            .summary
            .algorithms
            .iter()
            .map(|(k, v)| format!("`{k}`={v}"))
            .collect::<Vec<_>>()
            .join("，")
    ));
    md.push_str(&format!(
        "- 动作分布：{}。\n",
        report
            .summary
            .actions
            .iter()
            .map(|(k, v)| format!("`{k}`={v}"))
            .collect::<Vec<_>>()
            .join("，")
    ));
    md.push_str("\n> 状态含义：`supported_m0` = M0 引擎已实现该算法/动作/字段的基础语义；`needs_m1_impl` = 在 StartUp 闭包内、A3 必须实现或运行期显式 `unsupported_*`；`decision_required` = 需在 A0 决策确认；`unclassified` = 未归类（不允许，出现即失败）。字段级能力优先于算法级结论。\n\n");

    let render_class = |title: &str, rows: &[ClassRow], md: &mut String| {
        md.push_str(&format!("## {title}\n\n"));
        md.push_str(
            "| 名称 | 节点数 | 状态 | 说明 | 涉及节点（最多列 12 个） |\n|---|---:|---|---|---|\n",
        );
        for r in rows {
            let sample = if r.nodes.len() > 12 {
                format!(
                    "{} … (+{} 更多)",
                    r.nodes[..12].join(", "),
                    r.nodes.len() - 12
                )
            } else {
                r.nodes.join(", ")
            };
            md.push_str(&format!(
                "| `{}` | {} | `{}` | {} | {} |\n",
                r.name, r.count, r.status, r.note, sample
            ));
        }
        md.push('\n');
    };

    render_class("算法归类", &report.algorithms, &mut md);
    render_class("动作归类", &report.actions, &mut md);
    render_class("字段归类", &report.fields, &mut md);
    if !report.documentation_fields.is_empty() {
        render_class("注释字段（忽略）", &report.documentation_fields, &mut md);
    }

    if !report.dynamic_expressions.is_empty() {
        md.push_str("## 动态表达式静态近似\n\n");
        for e in &report.dynamic_expressions {
            md.push_str(&format!("- `{e}`（按操作数并集纳入闭包）\n"));
        }
        md.push('\n');
    }

    md.push_str("## 闭包外/边界能力决策（需确认，不静默忽略、不擅自扩范围）\n\n");
    for d in &report.decisions {
        md.push_str(&format!("### {} · {}（`{}`）\n\n", d.id, d.topic, d.scope));
        md.push_str("- 证据/位置：\n");
        for e in &d.evidence {
            md.push_str(&format!("  - {e}\n"));
        }
        md.push_str(&format!("- 待确认：{}\n", d.decision_required));
        md.push_str(&format!("- 建议：{}\n", d.recommendation));
        md.push_str(&format!("- 状态：`{}`\n\n", d.status));
    }

    if !report.unresolved.is_empty() {
        md.push_str("## 未解析引用（必须修复）\n\n");
        for u in &report.unresolved {
            md.push_str(&format!("- `{u}`\n"));
        }
        md.push('\n');
    }
    if !report.unclassified_fields.is_empty() {
        md.push_str("## 未归类字段（必须修复）\n\n");
        for u in &report.unclassified_fields {
            md.push_str(&format!("- `{u}`\n"));
        }
        md.push('\n');
    }

    md.push_str("## 闭包节点明细\n\n");
    md.push_str("| 节点 | 角色 | 算法 | 动作 | baseTask | 模板基任务 | 归一化别名 | 语义字段 |\n|---|---|---|---|---|---|---|---|\n");
    for n in &report.nodes {
        let alias = if n.aliases.is_empty() {
            "-".to_string()
        } else {
            n.aliases.join("<br>")
        };
        md.push_str(&format!(
            "| `{}` | {} | `{}` | `{}` | {} | {} | {} | {} |\n",
            n.node,
            n.role,
            n.algorithm,
            n.action,
            n.base_task
                .as_deref()
                .map(|s| format!("`{s}`"))
                .unwrap_or_else(|| "-".to_string()),
            n.template_base
                .as_deref()
                .map(|s| format!("`{s}`"))
                .unwrap_or_else(|| "-".to_string()),
            alias,
            n.fields.join(", ")
        ));
    }
    md.push('\n');
    md
}

/// Load the CN resource and run the scan (used by the xtask command and tests).
pub fn run_for_workspace(
    resource: &Path,
    variant: ClientVariant,
    lock: Option<&ResourceLock>,
) -> Result<StartupCoverageReport> {
    let set = ResourceSet::load(resource, variant, lock)
        .map_err(|e| anyhow::anyhow!("load resource {}: {e}", resource.display()))?;
    let commit = lock.map(|l| l.upstream.commit.clone());
    scan_startup(&set.nodes, "StartUp", variant, commit)
}

pub fn ensure_clean(report: &StartupCoverageReport) -> Result<()> {
    if !report.unresolved.is_empty() {
        bail!(
            "startup coverage has {} unresolved reference(s): {}",
            report.unresolved.len(),
            report.unresolved.join(", ")
        );
    }
    if !report.unclassified_fields.is_empty() {
        bail!(
            "startup coverage has {} unclassified field(s): {}",
            report.unclassified_fields.len(),
            report.unclassified_fields.join(", ")
        );
    }
    for row in report.algorithms.iter().chain(report.actions.iter()) {
        if row.status == "unclassified" {
            bail!("startup coverage has unclassified item `{}`", row.name);
        }
    }
    Ok(())
}

pub fn report_to_json(report: &StartupCoverageReport) -> Result<String> {
    Ok(format!("{}\n", serde_json::to_string_pretty(report)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn nodes_from(value: Value) -> BTreeMap<String, TaskNode> {
        let obj = value.as_object().expect("object");
        obj.iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    serde_json::from_value::<TaskNode>(v.clone()).unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn doc_fields_are_ignored_but_unknown_semantic_fields_are_not() {
        assert!(is_doc_field("Doc"));
        assert!(is_doc_field("doc"));
        assert!(is_doc_field("Doc2"));
        assert!(is_doc_field("postDelay_Doc"));
        assert!(is_doc_field("exceededNext_Doc"));
        assert!(is_doc_field("maxTimesDoc"));
        assert!(!is_doc_field("doctor"));
        assert!(!is_doc_field("fullMatch"));
        assert!(field_status("fullMatch").is_some());
        assert!(field_status("notARealField").is_none());
    }

    #[test]
    fn template_pseudo_tasks_expand_hash_next_with_prefix() {
        let nodes = nodes_from(json!({
            "Entry": { "algorithm": "JustReturn", "next": ["StartUpBegin"] },
            "StartUpBegin": { "algorithm": "JustReturn", "next": ["Wrap@Themes#next"] },
            "Themes": { "algorithm": "JustReturn", "next": ["Wake", "Main#next"] },
            "Main": { "algorithm": "JustReturn", "next": ["Target"] },
            "Wake": { "template": "Wake.png", "action": "ClickSelf" },
            "Target": { "template": "Target.png", "action": "ClickSelf" }
        }));
        let report = scan_startup(&nodes, "Entry", ClientVariant::Cn, None).unwrap();
        assert!(report.unresolved.is_empty(), "{:?}", report.unresolved);
        assert!(report.unclassified_fields.is_empty());
        let names: Vec<&str> = report.nodes.iter().map(|n| n.node.as_str()).collect();
        assert!(names.contains(&"Wake"));
        assert!(names.contains(&"Target"));
        // `Wrap@Main#next` expands Main's next list inline; Main itself is not executed.
        assert!(!names.contains(&"Main"));
        let wake = report.nodes.iter().find(|n| n.node == "Wake").unwrap();
        assert!(wake.aliases.iter().any(|a| a == "Wrap@Wake"));
        let target = report.nodes.iter().find(|n| n.node == "Target").unwrap();
        assert!(target.aliases.iter().any(|a| a == "Wrap@Target"));
    }

    #[test]
    fn base_task_inheritance_and_explicit_overlay_are_kept() {
        let nodes = nodes_from(json!({
            "StartAtHome": { "baseTask": "Home", "action": "DoNothing", "next": ["Overlay@Home"] },
            "Home": { "algorithm": "JustReturn", "action": "Stop", "template": "Home.png" },
            "Overlay@Home": { "Doc": "例如 StartUp@OfflineConfirm", "action": "DoNothing" }
        }));
        let report = scan_startup(&nodes, "StartAtHome", ClientVariant::Cn, None).unwrap();
        assert!(report.unresolved.is_empty(), "{:?}", report.unresolved);
        // Home is reached first as an executable implicit base; Overlay@Home is an explicit
        // template node inheriting Home's algorithm/action defaults.
        let home = report.nodes.iter().find(|n| n.node == "Home").unwrap();
        assert_eq!(home.action, "Stop");
        let overlay = report
            .nodes
            .iter()
            .find(|n| n.node == "Overlay@Home")
            .expect("explicit overlay node");
        assert_eq!(overlay.action, "DoNothing");
        assert_eq!(overlay.algorithm, "JustReturn");
        assert_eq!(overlay.template_base.as_deref(), Some("Home"));
    }

    #[test]
    fn real_cn_startup_closure_is_fully_classified() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("vendor/MaaAssistantArknights/resource");
        if !root.join("tasks/tasks.json").exists() {
            eprintln!("skip: vendor resource not present at {}", root.display());
            return;
        }
        let report = run_for_workspace(&root, ClientVariant::Cn, None).unwrap();
        ensure_clean(&report).unwrap();
        assert!(report.summary.alias_count >= 90, "{:?}", report.summary);
        assert!(
            report.summary.executable_raw_nodes >= 70,
            "{:?}",
            report.summary
        );
        assert_eq!(report.summary.unresolved_count, 0);
        assert_eq!(report.summary.unclassified_field_count, 0);
        for expected in ["MatchTemplate", "OcrDetect", "JustReturn"] {
            assert!(
                report.algorithms.iter().any(|r| r.name == expected),
                "missing algorithm {expected}"
            );
        }
        assert!(report.fields.iter().any(|r| r.name == "fullMatch"));
        assert!(report.fields.iter().any(|r| r.name == "maskRange"));
        assert!(report.actions.iter().any(|r| r.name == "Swipe"));
        assert!(report.decisions.iter().any(|d| d.id == "D1"));
    }

    #[test]
    fn documentation_fields_are_recorded_in_report() {
        let nodes = nodes_from(json!({
            "Entry": {
                "algorithm": "JustReturn",
                "action": "Stop",
                "Doc": "entry comment",
                "postDelay_Doc": "delay comment"
            }
        }));
        let report = scan_startup(&nodes, "Entry", ClientVariant::Cn, None).unwrap();
        assert!(report.unclassified_fields.is_empty());
        let doc_names: Vec<&str> = report
            .documentation_fields
            .iter()
            .map(|r| r.name.as_str())
            .collect();
        assert!(doc_names.contains(&"Doc"), "got {doc_names:?}");
        assert!(doc_names.contains(&"postDelay_Doc"), "got {doc_names:?}");
        // Semantic node fields must still exclude doc fields.
        let entry = report.nodes.iter().find(|n| n.node == "Entry").unwrap();
        assert!(!entry.fields.iter().any(|f| is_doc_field(f)));
    }

    #[test]
    fn cycle_truncation_does_not_poison_memo_cache() {
        // Mutual recursion: A -> B#next, B -> A#next + Target.
        // Expanding A first hits a cycle at A, so B's expansion during A's call is incomplete
        // and must not be cached; expanding B directly afterward must still see Target and A's entries.
        let nodes = nodes_from(json!({
            "A": { "algorithm": "JustReturn", "next": ["B#next", "OnlyA"] },
            "B": { "algorithm": "JustReturn", "next": ["A#next", "OnlyB"] },
            "OnlyA": { "algorithm": "JustReturn", "action": "Stop" },
            "OnlyB": { "algorithm": "JustReturn", "action": "Stop" }
        }));
        let mut g = Scanner::new(&nodes);
        let a_next = g.expand_field("A", "next");
        assert!(a_next.contains(&"OnlyA".to_string()));
        assert!(a_next.contains(&"OnlyB".to_string()));
        let b_next = g.expand_field("B", "next");
        assert!(b_next.contains(&"OnlyA".to_string()), "got {b_next:?}");
        assert!(b_next.contains(&"OnlyB".to_string()), "got {b_next:?}");
    }

    #[test]
    fn expression_prefix_stays_scoped_and_multipliers_are_not_unresolved() {
        let nodes = nodes_from(json!({
            "Entry": {
                "algorithm": "JustReturn",
                "next": ["Wrap@(Alpha+Beta)+Gamma", "Gamma*10"]
            },
            "Alpha": { "algorithm": "JustReturn", "action": "Stop" },
            "Beta": { "algorithm": "JustReturn", "action": "Stop" },
            "Gamma": { "algorithm": "JustReturn", "action": "Stop" }
        }));
        let report = scan_startup(&nodes, "Entry", ClientVariant::Cn, None).unwrap();
        assert!(
            report.unresolved.is_empty(),
            "unexpected unresolved: {:?}",
            report.unresolved
        );
        let alpha = report.nodes.iter().find(|n| n.node == "Alpha").unwrap();
        assert!(alpha.aliases.iter().any(|a| a == "Wrap@Alpha"));
        let beta = report.nodes.iter().find(|n| n.node == "Beta").unwrap();
        assert!(beta.aliases.iter().any(|a| a == "Wrap@Beta"));
        let gamma = report.nodes.iter().find(|n| n.node == "Gamma").unwrap();
        assert!(
            !gamma.aliases.iter().any(|a| a == "Wrap@Gamma"),
            "Wrap@ must not leak outside parentheses: {:?}",
            gamma.aliases
        );
    }

    #[test]
    fn dangling_and_implicit_template_base_task_are_handled() {
        let nodes = nodes_from(json!({
            "Entry": {
                "algorithm": "JustReturn",
                "next": ["ImplicitBaseChild", "DanglingBaseChild"]
            },
            "Base": {
                "algorithm": "JustReturn",
                "action": "ClickSelf",
                "template": "Base.png"
            },
            "ImplicitBaseChild": {
                "baseTask": "Wrap@Base",
                "action": "Stop"
            },
            "DanglingBaseChild": {
                "baseTask": "MissingBaseNode",
                "action": "Stop"
            }
        }));
        let report = scan_startup(&nodes, "Entry", ClientVariant::Cn, None).unwrap();
        assert!(
            report.unresolved.iter().any(|u| u == "MissingBaseNode"),
            "dangling baseTask must be reported unresolved: {:?}",
            report.unresolved
        );
        let base = report
            .nodes
            .iter()
            .find(|n| n.node == "Base")
            .expect("implicit template baseTask must resolve Base");
        assert!(
            base.aliases.iter().any(|a| a == "Wrap@Base"),
            "implicit template baseTask alias must be recorded: {:?}",
            base.aliases
        );
    }
}
