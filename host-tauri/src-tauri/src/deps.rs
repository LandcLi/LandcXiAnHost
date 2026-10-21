// deps.rs — 插件依赖图与拓扑排序
//
// 设计要点：
//   1. 扫描所有已安装插件的 manifest，构建邻接表
//   2. Kahn 算法做拓扑排序：依赖项在前，被依赖项在后（即"A 依赖 B"，则 B 排在 A 前面）
//   3. 检测循环依赖：拓扑排序后剩余入度非零节点构成环
//   4. 校验依赖满足：缺依赖 / 版本不符 → 报错让用户先解决
//
// 用法（manager.ensure_loaded 调用）：
//   let order = topological_sort(&manifests)?;
//   for id in order { ensure_loaded(id)?; }
//
// 直接激活某插件时不需要全拓扑排序，只要递归确保它所有依赖都加载即可。

use crate::manifest::{semver_match, PluginManifest};
use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Debug, Clone)]
pub struct DepError {
    pub code: String,
    pub message: String,
}

impl DepError {
    pub fn new(code: &str, msg: impl Into<String>) -> Self {
        Self { code: code.to_string(), message: msg.into() }
    }
}

/// 一次依赖图校验：返回所有错误（缺失/版本不符/循环）
/// manifests: key = plugin_id, value = PluginManifest
pub fn validate_dependencies(manifests: &HashMap<String, PluginManifest>) -> Result<(), Vec<DepError>> {
    let mut errors: Vec<DepError> = Vec::new();

    // 1. 每个插件的依赖必须已安装且版本匹配
    for (id, m) in manifests {
        for (dep_id, constraint) in &m.dependencies {
            let dep = match manifests.get(dep_id) {
                Some(d) => d,
                None => {
                    errors.push(DepError::new(
                        "DEP_MISSING",
                        format!("插件 {id} 依赖 {dep_id}，但未安装"),
                    ));
                    continue;
                }
            };
            if !semver_match(constraint, &dep.version) {
                errors.push(DepError::new(
                    "DEP_VERSION_MISMATCH",
                    format!("插件 {id} 需要 {dep_id} {constraint}，已安装 {}", dep.version),
                ));
            }
        }
    }

    // 2. 循环依赖检测
    if let Err(cycle) = detect_cycle(manifests) {
        let names = cycle.join(" → ");
        errors.push(DepError::new("CYCLIC_DEP", format!("检测到循环依赖: {names}")));
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Kahn 算法拓扑排序：返回的 Vec 中，依赖项排在被依赖项前面
/// 例如 A 依赖 B，则结果里 B 在 A 之前
pub fn topological_sort(manifests: &HashMap<String, PluginManifest>) -> Result<Vec<String>, DepError> {
    // 邻接表：A → 列表中的 [B,C] 表示 A 依赖 B、C（即 A 的依赖列表）
    // 反向图：在 Kahn 中我们要从入度为 0 的节点（没有依赖的插件）开始
    // in_degree[A] = A.dependencies.len()

    let mut in_degree: HashMap<String, usize> = HashMap::new();
    let mut dependents: HashMap<String, Vec<String>> = HashMap::new(); // B → [依赖 B 的插件们]

    for id in manifests.keys() {
        in_degree.insert(id.clone(), 0);
        dependents.insert(id.clone(), Vec::new());
    }

    for (id, m) in manifests {
        let deps_count = m.dependencies.len();
        in_degree.insert(id.clone(), deps_count);
        for dep_id in m.dependencies.keys() {
            if let Some(v) = dependents.get_mut(dep_id) {
                v.push(id.clone());
            }
        }
    }

    let mut queue: VecDeque<String> = in_degree
        .iter()
        .filter_map(|(id, &d)| if d == 0 { Some(id.clone()) } else { None })
        .collect();
    {
        let mut v: Vec<String> = queue.drain(..).collect();
        v.sort();
        queue.extend(v);
    }

    let mut result = Vec::with_capacity(manifests.len());

    while let Some(id) = queue.pop_front() {
        result.push(id.clone());
        if let Some(deps_list) = dependents.get(&id) {
            for dep in deps_list {
                if let Some(d) = in_degree.get_mut(dep) {
                    *d = d.saturating_sub(1);
                    if *d == 0 {
                        queue.push_back(dep.clone());
                    }
                }
            }
        }
        // 重新排序队列（确保依赖项先激活的稳定顺序）
        let mut v: Vec<String> = queue.drain(..).collect();
        v.sort();
        queue.extend(v);
    }

    if result.len() != manifests.len() {
        // 剩余节点构成环
        let cycle: Vec<String> = manifests
            .keys()
            .filter(|id| in_degree.get(*id).copied().unwrap_or(0) > 0)
            .cloned()
            .collect();
        let names = cycle.join(" → ");
        return Err(DepError::new("CYCLIC_DEP", format!("检测到循环依赖: {names}")));
    }

    Ok(result)
}

/// 检测循环依赖（DFS）。返回 Err(cycle_list) 表示有环，环数组里第一个和最后一个元素相同
fn detect_cycle(manifests: &HashMap<String, PluginManifest>) -> Result<(), Vec<String>> {
    let mut visited: HashSet<String> = HashSet::new();
    let mut on_stack: HashSet<String> = HashSet::new();
    let mut stack: Vec<String> = Vec::new();

    fn dfs(
        id: &str,
        manifests: &HashMap<String, PluginManifest>,
        visited: &mut HashSet<String>,
        on_stack: &mut HashSet<String>,
        stack: &mut Vec<String>,
    ) -> Result<(), Vec<String>> {
        if on_stack.contains(id) {
            // 找到环
            let cycle_start = stack.iter().position(|x| x == id).unwrap_or(0);
            let mut cycle: Vec<String> = stack[cycle_start..].to_vec();
            cycle.push(id.to_string());
            return Err(cycle);
        }
        if visited.contains(id) {
            return Ok(());
        }
        visited.insert(id.to_string());
        on_stack.insert(id.to_string());
        stack.push(id.to_string());

        if let Some(m) = manifests.get(id) {
            for dep_id in m.dependencies.keys() {
                if let Err(e) = dfs(dep_id, manifests, visited, on_stack, stack) {
                    return Err(e);
                }
            }
        }

        on_stack.remove(id);
        stack.pop();
        Ok(())
    }

    for id in manifests.keys() {
        if !visited.contains(id) {
            if let Err(cycle) = dfs(id, manifests, &mut visited, &mut on_stack, &mut stack) {
                return Err(cycle);
            }
        }
    }
    Ok(())
}

/// 获取某插件递归依赖的所有插件（传递闭包，不含自己）
/// 用于 ensure_loaded(A) 时先把所有依赖 ensure_loaded
pub fn transitive_deps(id: &str, manifests: &HashMap<String, PluginManifest>) -> Vec<String> {
    let mut visited: HashSet<String> = HashSet::new();
    let mut result: Vec<String> = Vec::new();
    fn walk(
        id: &str,
        manifests: &HashMap<String, PluginManifest>,
        visited: &mut HashSet<String>,
        result: &mut Vec<String>,
    ) {
        if let Some(m) = manifests.get(id) {
            for dep_id in m.dependencies.keys() {
                if !visited.contains(dep_id) {
                    visited.insert(dep_id.clone());
                    result.push(dep_id.clone());
                    walk(dep_id, manifests, visited, result);
                }
            }
        }
    }
    walk(id, manifests, &mut visited, &mut result);
    result
}

/// 获取直接依赖某插件的所有插件（反向邻接）
/// 用于卸载保护：deactivate(B) 时检查是否还有插件依赖 B
pub fn dependents_of(id: &str, manifests: &HashMap<String, PluginManifest>) -> Vec<String> {
    let mut result = Vec::new();
    for (other_id, m) in manifests {
        if m.dependencies.contains_key(id) {
            result.push(other_id.clone());
        }
    }
    result
}