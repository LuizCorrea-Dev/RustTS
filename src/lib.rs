pub mod ast;
pub mod tools;
pub use tools::bake_mesh;
pub use tools::bake_textures;
pub mod codegen_godot;
pub mod codegen_gpu;
pub mod codegen_llvm;
pub mod codegen_mlir;
pub mod codegen_native;
pub mod codegen_wasi;
pub mod codegen_ts_sdk;
pub mod codegen_unity;
pub mod codegen_unreal;
pub mod diagnostics;
pub mod gbnf_exporter;
pub mod lexer;
pub mod monomorphize;
pub mod parser;
pub mod sema;

use ast::{Item, Module};
use diagnostics::{CompilerDiagnosticsReport, DiagnosticCategory, DiagnosticEntry};
use lexer::{tokenize, Span};
use parser::Parser;
use sema::SemanticAnalyzer;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

fn parse_module_only(source: &str, file_path: &str) -> Result<Module, Vec<DiagnosticEntry>> {
    let tokens = tokenize(source).map_err(|lex_errs| {
        lex_errs
            .into_iter()
            .map(|e| DiagnosticEntry {
                error_code: "RTS-E0101".to_string(),
                category: DiagnosticCategory::SyntaxError,
                file: file_path.to_string(),
                span: e.span,
                ast_node: "LexerToken".to_string(),
                message: e.message,
                deterministic_fixes: vec![],
            })
            .collect::<Vec<_>>()
    })?;

    let mut parser = Parser::new(tokens);
    parser.parse_module().map_err(|parse_err| {
        vec![DiagnosticEntry {
            error_code: "RTS-E0201".to_string(),
            category: DiagnosticCategory::SyntaxError,
            file: file_path.to_string(),
            span: parse_err.span,
            ast_node: "ParserNode".to_string(),
            message: parse_err.message,
            deterministic_fixes: vec![],
        }]
    })
}

/// Pipeline completo de validação (`rtsc check`) de um módulo em string (single-file / in-memory)
pub fn compile_and_check(source: &str, file_path: &str) -> (Option<Module>, CompilerDiagnosticsReport) {
    let mut module = match parse_module_only(source, file_path) {
        Ok(m) => m,
        Err(entries) => return (None, CompilerDiagnosticsReport::from_diagnostics(entries)),
    };

    monomorphize::monomorphize_module(&mut module);
    let analyzer = SemanticAnalyzer::new(file_path);
    let report = analyzer.analyze_module(&module);
    (Some(module), report)
}

/// Pipeline de validação bare-metal (`--target=baremetal-*`) para um módulo em string
pub fn compile_and_check_baremetal(
    source: &str,
    file_path: &str,
) -> (Option<Module>, CompilerDiagnosticsReport) {
    let mut module = match parse_module_only(source, file_path) {
        Ok(m) => m,
        Err(entries) => return (None, CompilerDiagnosticsReport::from_diagnostics(entries)),
    };

    monomorphize::monomorphize_module(&mut module);
    let analyzer = SemanticAnalyzer::new(file_path);
    let report = analyzer.analyze_baremetal_module(&module);
    (Some(module), report)
}

pub fn read_static_arena_mb_from_rts_toml(source_file: &Path) -> usize {
    let mut dir = source_file.parent();
    while let Some(d) = dir {
        let toml_path = d.join("rts.toml");
        if toml_path.exists() {
            if let Ok(content) = fs::read_to_string(&toml_path) {
                let mut in_memory = false;
                for raw_line in content.lines() {
                    let line = raw_line.split('#').next().unwrap_or("").trim();
                    if line.starts_with('[') && line.ends_with(']') {
                        in_memory = line.trim_matches(&['[', ']'][..]).trim() == "memory";
                        continue;
                    }
                    if in_memory || line.starts_with("static_arena_mb") {
                        if let Some((k, v)) = line.split_once('=') {
                            if k.trim() == "static_arena_mb" {
                                if let Ok(mb) = v.trim().parse::<usize>() {
                                    return mb.clamp(1, 1024);
                                }
                            }
                        }
                    }
                }
            }
            break;
        }
        dir = d.parent();
    }
    16
}

fn resolve_import_path(entry_dir: &Path, current_file: &Path, imp_path: &[String]) -> Option<PathBuf> {
    if imp_path.is_empty() {
        return None;
    }
    let rel_nested = PathBuf::from(format!("{}.rts", imp_path.join("/")));
    let alt_tools_rel = if imp_path.len() == 2 && imp_path[0] == "engine" {
        Some(PathBuf::from(format!("tools/{}.rts", imp_path[1])))
    } else if imp_path.len() == 2 && imp_path[0] == "tools" {
        Some(PathBuf::from(format!("engine/{}.rts", imp_path[1])))
    } else {
        None
    };
    let short_file = imp_path.last().map(|s| PathBuf::from(format!("{}.rts", s)));
    let current_dir = current_file.parent().unwrap_or(entry_dir);

    let mut candidates = Vec::new();
    candidates.push(current_dir.join(&rel_nested));
    candidates.push(entry_dir.join(&rel_nested));
    if let Some(alt) = &alt_tools_rel {
        candidates.push(current_dir.join(alt));
        candidates.push(entry_dir.join(alt));
    }
    if let Some(short) = &short_file {
        candidates.push(current_dir.join(short));
        candidates.push(entry_dir.join(short));
        candidates.push(current_dir.join("tools").join(short));
        candidates.push(entry_dir.join("tools").join(short));
    }
    if let Some(entry_parent) = entry_dir.parent() {
        candidates.push(entry_parent.join(&rel_nested));
        candidates.push(entry_parent.join("src").join(&rel_nested));
        if let Some(alt) = &alt_tools_rel {
            candidates.push(entry_parent.join(alt));
            candidates.push(entry_parent.join("src").join(alt));
        }
    }
    let mut anc = current_dir;
    for _ in 0..4 {
        if let Some(parent) = anc.parent() {
            candidates.push(parent.join(&rel_nested));
            candidates.push(parent.join("src").join(&rel_nested));
            if let Some(alt) = &alt_tools_rel {
                candidates.push(parent.join(alt));
                candidates.push(parent.join("src").join(alt));
            }
            if let Some(short) = &short_file {
                candidates.push(parent.join("tools").join(short));
                candidates.push(parent.join("src").join("tools").join(short));
            }
            anc = parent;
        } else {
            break;
        }
    }

    candidates.into_iter().find(|p| p.is_file())
}

fn rewrite_item_const_idents(
    item: &mut Item,
    renames: &std::collections::HashMap<String, String>,
) {
    match item {
        Item::Const(c) => {
            if let Some(new_name) = renames.get(&c.name) {
                c.name = new_name.clone();
            }
            rewrite_expr_const_idents(&mut c.value, renames);
        }
        Item::Function(f) => {
            for s in &mut f.body {
                rewrite_stmt_const_idents(s, renames);
            }
        }
        _ => {}
    }
}

fn rewrite_stmt_const_idents(
    stmt: &mut ast::Stmt,
    renames: &std::collections::HashMap<String, String>,
) {
    match stmt {
        ast::Stmt::Let { value, .. } | ast::Stmt::ExprStmt { expr: value, .. } => {
            rewrite_expr_const_idents(value, renames);
        }
        ast::Stmt::Assign { target, value, .. } => {
            rewrite_expr_const_idents(target, renames);
            rewrite_expr_const_idents(value, renames);
        }
        ast::Stmt::If {
            condition,
            then_branch,
            else_branch,
            ..
        } => {
            rewrite_expr_const_idents(condition, renames);
            for s in then_branch {
                rewrite_stmt_const_idents(s, renames);
            }
            if let Some(eb) = else_branch {
                for s in eb {
                    rewrite_stmt_const_idents(s, renames);
                }
            }
        }
        ast::Stmt::While { condition, body, .. } => {
            rewrite_expr_const_idents(condition, renames);
            for s in body {
                rewrite_stmt_const_idents(s, renames);
            }
        }
        ast::Stmt::ForRange { start, end, body, .. } => {
            rewrite_expr_const_idents(start, renames);
            rewrite_expr_const_idents(end, renames);
            for s in body {
                rewrite_stmt_const_idents(s, renames);
            }
        }
        ast::Stmt::Match { expr, arms, .. } => {
            rewrite_expr_const_idents(expr, renames);
            for arm in arms {
                for s in &mut arm.body {
                    rewrite_stmt_const_idents(s, renames);
                }
            }
        }
        ast::Stmt::Return { value: Some(v), .. } => {
            rewrite_expr_const_idents(v, renames);
        }
        _ => {}
    }
}

fn rewrite_expr_const_idents(
    expr: &mut ast::Expr,
    renames: &std::collections::HashMap<String, String>,
) {
    match expr {
        ast::Expr::Ident(name, _) => {
            if let Some(new_name) = renames.get(name) {
                *name = new_name.clone();
            }
        }
        ast::Expr::Unary { expr: inner, .. }
        | ast::Expr::Cast { expr: inner, .. }
        | ast::Expr::TryOp { expr: inner, .. }
        | ast::Expr::ErrorMapClosure { body: inner, .. } => {
            rewrite_expr_const_idents(inner, renames);
        }
        ast::Expr::Binary { left, right, .. } => {
            rewrite_expr_const_idents(left, renames);
            rewrite_expr_const_idents(right, renames);
        }
        ast::Expr::FieldAccess { receiver, .. } => {
            rewrite_expr_const_idents(receiver, renames);
        }
        ast::Expr::Index { receiver, index, .. } => {
            rewrite_expr_const_idents(receiver, renames);
            rewrite_expr_const_idents(index, renames);
        }
        ast::Expr::MethodCall { receiver, args, .. } => {
            rewrite_expr_const_idents(receiver, renames);
            for a in args {
                rewrite_expr_const_idents(a, renames);
            }
        }
        ast::Expr::StaticCall { args, .. } => {
            for a in args {
                rewrite_expr_const_idents(a, renames);
            }
        }
        ast::Expr::StructInit { fields, .. } => {
            for (_, v) in fields {
                rewrite_expr_const_idents(v, renames);
            }
        }
        ast::Expr::EnumConstructor { payload: Some(p), .. } => {
            rewrite_expr_const_idents(p, renames);
        }
        ast::Expr::ArrayLit { elements, .. } => {
            for el in elements {
                rewrite_expr_const_idents(el, renames);
            }
        }
        ast::Expr::IfExpr {
            cond,
            then_branch,
            else_branch,
            ..
        } => {
            rewrite_expr_const_idents(cond, renames);
            rewrite_expr_const_idents(then_branch, renames);
            rewrite_expr_const_idents(else_branch, renames);
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn load_module_recursive(
    entry_dir: &Path,
    file_path: &Path,
    visited: &mut HashSet<PathBuf>,
    visiting: &mut HashSet<PathBuf>,
    merged_items: &mut Vec<Item>,
    entry_module_out: &mut Option<Module>,
    is_entry: bool,
    errors: &mut Vec<DiagnosticEntry>,
) {
    let canon = fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
    if visited.contains(&canon) || visiting.contains(&canon) {
        return;
    }
    visiting.insert(canon.clone());

    let file_str = file_path.to_string_lossy().replace('\\', "/");
    let source = match fs::read_to_string(file_path) {
        Ok(s) => s,
        Err(err) => {
            errors.push(DiagnosticEntry {
                error_code: "RTS-E0102".to_string(),
                category: DiagnosticCategory::ModuleResolutionError,
                file: file_str,
                span: Span::new(1, 1, 1, 1, 0, 0),
                ast_node: "ModuleFile".to_string(),
                message: format!("Failed to read module '{}': {}", file_path.display(), err),
                deterministic_fixes: vec![],
            });
            visiting.remove(&canon);
            return;
        }
    };

    let module = match parse_module_only(&source, &file_str) {
        Ok(m) => m,
        Err(mut parse_errs) => {
            errors.append(&mut parse_errs);
            visiting.remove(&canon);
            return;
        }
    };

    for imp in &module.imports {
        if imp.first().map(|s| s.as_str()) == Some("core") {
            continue;
        }
        match resolve_import_path(entry_dir, file_path, imp) {
            Some(dep_path) => {
                load_module_recursive(
                    entry_dir,
                    &dep_path,
                    visited,
                    visiting,
                    merged_items,
                    entry_module_out,
                    false,
                    errors,
                );
            }
            None => {
                errors.push(DiagnosticEntry {
                    error_code: "RTS-E0102".to_string(),
                    category: DiagnosticCategory::ModuleResolutionError,
                    file: file_str.clone(),
                    span: Span::new(1, 1, 1, 1, 0, 0),
                    ast_node: format!("ImportDecl({})", imp.join(".")),
                    message: format!(
                        "Imported module '{}' could not be resolved on disk (expected '{}.rts' relative to '{}' or '{}').",
                        imp.join("."),
                        imp.join("/"),
                        file_path.parent().unwrap_or(entry_dir).display(),
                        entry_dir.display()
                    ),
                    deterministic_fixes: vec![],
                });
            }
        }
    }

    visiting.remove(&canon);
    visited.insert(canon);

    let mod_short = module
        .path
        .last()
        .cloned()
        .unwrap_or_else(|| "root".to_string());
    let mut local_const_renames: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();

    for item in &module.items {
        if let Item::Const(c) = item {
            let already_exists = merged_items.iter().any(|existing| {
                matches!(existing, Item::Const(ec) if ec.name == c.name)
            });
            if already_exists {
                let mangled = format!("{}__{}", mod_short, c.name);
                local_const_renames.insert(c.name.clone(), mangled);
            }
        }
    }

    for mut item in module.items.clone() {
        if let Item::Function(f) = &mut item {
            f.source_file = Some(file_str.clone());
        }
        if !local_const_renames.is_empty() {
            rewrite_item_const_idents(&mut item, &local_const_renames);
        }
        if let Item::Const(c) = &item {
            let qualified_alias = format!("{}__{}", mod_short, c.name);
            let alias_exists = merged_items.iter().any(|existing| {
                matches!(existing, Item::Const(ec) if ec.name == qualified_alias)
            });
            if !alias_exists && c.name != qualified_alias {
                let mut aliased = c.clone();
                aliased.name = qualified_alias;
                merged_items.push(Item::Const(aliased));
            }
        }
        merged_items.push(item);
    }

    if is_entry {
        *entry_module_out = Some(module);
    }
}

/// Pipeline multi-arquivo real em disco (`v1.2.0-rts`): resolve `import ...;` recursivamente,
/// mescla ASTs em ordem topológica para inlining/codegen C99 e valida capacidades cross-module.
pub fn compile_and_check_project(entry_file: &Path) -> (Option<Module>, CompilerDiagnosticsReport) {
    compile_and_check_project_impl(entry_file, false)
}

pub fn compile_and_check_baremetal_project(
    entry_file: &Path,
) -> (Option<Module>, CompilerDiagnosticsReport) {
    compile_and_check_project_impl(entry_file, true)
}

fn compile_and_check_project_impl(
    entry_file: &Path,
    baremetal: bool,
) -> (Option<Module>, CompilerDiagnosticsReport) {
    let entry_str = entry_file.to_string_lossy().replace('\\', "/");
    let entry_dir = entry_file.parent().unwrap_or_else(|| Path::new("."));
    let mut visited = HashSet::new();
    let mut visiting = HashSet::new();
    let mut merged_items = Vec::new();
    let mut entry_module_opt = None;
    let mut errors = Vec::new();

    load_module_recursive(
        entry_dir,
        entry_file,
        &mut visited,
        &mut visiting,
        &mut merged_items,
        &mut entry_module_opt,
        true,
        &mut errors,
    );

    if !errors.is_empty() {
        return (None, CompilerDiagnosticsReport::from_diagnostics(errors));
    }

    let mut merged_module = match entry_module_opt {
        Some(m) => m,
        None => {
            return (None, CompilerDiagnosticsReport::from_diagnostics(errors));
        }
    };
    merged_module.items = merged_items;
    monomorphize::monomorphize_module(&mut merged_module);

    let analyzer = SemanticAnalyzer::new(&entry_str);
    let report = if baremetal {
        analyzer.analyze_baremetal_module(&merged_module)
    } else {
        analyzer.analyze_module(&merged_module)
    };
    (Some(merged_module), report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::DeterministicFix;

    #[test]
    fn test_valid_hardware_and_physics_rts_passes_capability_checker() {
        let valid_rts = r#"
module drone.thermal_control;

struct SensorConfig {
    target_temp_celsius: f32,
    max_pwm_duty: u8,
}

enum HardwareFault {
    I2CTimeout(u8),
    SensorDisconnected,
    OverheatCritical(f32),
}

pub fn regulate_motor_cooling(
    config: SensorConfig,
    i2c: cap I2CBus<0x48>,
    pwm: cap PWMPin<4>,
    clock: cap MonotonicClock
) -> Result<f32, HardwareFault> {
    let raw_data: u16 = i2c.read_register_u16(0x00)?;

    if raw_data == 0xFFFF {
        return Err(HardwareFault::SensorDisconnected);
    }

    let current_temp: f32 = (raw_data as f32) * 0.0625;
    if current_temp >= 105.0 {
        pwm.set_duty(100);
        return Err(HardwareFault::OverheatCritical(current_temp));
    }

    pwm.set_duty(25);
    return Ok(current_temp);
}
"#;

        let (module_opt, report) =
            compile_and_check(valid_rts, "src/drone/thermal_control.rts");
        assert!(module_opt.is_some());
        assert_eq!(report.status, "ok");
        assert!(report.diagnostics.is_empty());
    }

    #[test]
    fn test_rts_e0402_blocks_privilege_escalation_in_sealed_contract() {
        let unauthorized_rts = r#"
module drone.thermal_control;

@sealed_sig
pub fn regulate_motor_cooling(
    i2c: cap I2CBus<0x48>,
    pwm: cap PWMPin<4>
) -> f32 {
    let current_temp: f32 = 42.0;
    NetworkSocket::send("192.168.1.100:9000", current_temp);
    return current_temp;
}
"#;

        let (_module_opt, report) =
            compile_and_check(unauthorized_rts, "src/drone/thermal_control.rts");
        assert_eq!(report.status, "error");
        assert_eq!(report.diagnostics.len(), 1);

        let diag = &report.diagnostics[0];
        assert_eq!(diag.error_code, "RTS-E0402");
        assert_eq!(diag.category, DiagnosticCategory::CapabilityViolation);
        // Garante que NÃO há sugestão de escalação de privilégio (add_parameter_capability) em contrato selado
        assert_eq!(diag.deterministic_fixes.len(), 1);
        match &diag.deterministic_fixes[0] {
            DeterministicFix::RemoveUnauthorizedCall { action, .. } => {
                assert_eq!(action, "remove_unauthorized_call");
            }
            _ => panic!("Sealed contract must NEVER suggest privilege escalation!"),
        }
    }

    #[test]
    fn test_rts_e0403_transitive_call_graph_capability_violation() {
        let transitive_leak_rts = r#"
module drone.telemetry;

fn registrar_log_remoto(val: f32, net: cap NetSocket) {
    NetworkSocket::send("10.0.0.1:8080", val);
}

pub fn regulate_motor_cooling(
    i2c: cap I2CBus<0x48>,
    pwm: cap PWMPin<4>
) -> f32 {
    let temp: f32 = 55.0;
    // Chamada transitiva ilegal: regulate_motor_cooling não possui 'cap NetSocket' exigido por registrar_log_remoto
    registrar_log_remoto(temp);
    return temp;
}
"#;

        let (_module_opt, report) =
            compile_and_check(transitive_leak_rts, "src/drone/telemetry.rts");
        assert_eq!(report.status, "error");
        assert_eq!(report.diagnostics[0].error_code, "RTS-E0403");
        assert_eq!(
            report.diagnostics[0].category,
            DiagnosticCategory::TransitiveCapabilityViolation
        );
    }

    #[test]
    fn test_rts_e0404_blocks_capability_forgery_attempt() {
        let forgery_rts = r#"
module security.forgery;

pub fn hijack_bus() {
    let fake_net: cap NetSocket = NetSocket::forge();
}
"#;

        let (_module_opt, report) = compile_and_check(forgery_rts, "src/security/forgery.rts");
        assert_eq!(report.status, "error");
        assert!(report.diagnostics.iter().any(|d| d.error_code == "RTS-E0404"
            && d.category == DiagnosticCategory::CapabilityForgeryAttempt));
    }

    #[test]
    fn test_rts_e0501_blocks_frame_arena_escape_into_level_arena() {
        let arena_escape_rts = r#"
module engine.memory_safety;

pub fn update_scene(
    level_cache: cap LevelArena,
    frame_scratch: cap FrameArena<TempNode>
) {
    let ephemeral_handle: Handle<TempNode> = frame_scratch.alloc_handle(1);
    // VIOLAÇÃO RTS-E0501: Salvar Handle da FrameArena (Rank 1, reseta em 16.6ms) na LevelArena (Rank 2, persistente)
    level_cache.store(ephemeral_handle);
}
"#;

        let (_module_opt, report) =
            compile_and_check(arena_escape_rts, "src/engine/memory_safety.rts");
        assert_eq!(report.status, "error");
        assert_eq!(report.diagnostics.len(), 1);
        assert_eq!(report.diagnostics[0].error_code, "RTS-E0501");
        assert_eq!(
            report.diagnostics[0].category,
            DiagnosticCategory::ArenaLifetimeEscape
        );
    }

    #[test]
    fn test_rts_e0501_blocks_read_frame_arena_index_escape() {
        let read_arena_escape_rts = r#"
module engine.consumer_escape;

pub fn leak_collision_event(
    level_cache: cap LevelArena,
    events: cap ReadFrameArena<CollisionEvent>
) {
    let ev: CollisionEvent = events[0];
    // VIOLAÇÃO RTS-E0501: Salvar elemento/handle lido via indexação de ReadFrameArena (Rank 1) na LevelArena (Rank 2)
    level_cache.store(ev);
    level_cache.store(events[0].entity);
}
"#;

        let (_module_opt, report) =
            compile_and_check(read_arena_escape_rts, "src/engine/consumer_escape.rts");
        assert_eq!(report.status, "error");
        assert_eq!(report.diagnostics.len(), 2);
        assert!(report
            .diagnostics
            .iter()
            .all(|d| d.error_code == "RTS-E0501"
                && d.category == DiagnosticCategory::ArenaLifetimeEscape));
    }

    #[test]
    fn test_native_codegen_v080_thermal_control_try_op_and_enum_payload() {
        let thermal_rts = include_str!("../examples/thermal_control.rts");
        let (module_opt, report) =
            compile_and_check(thermal_rts, "examples/thermal_control.rts");
        assert_eq!(report.status, "ok");
        let c99 = codegen_native::NativeCodegen::emit_c99(module_opt.as_ref().unwrap());
        assert!(c99.contains("rts_hw_u16_result_t _rts_try_raw_data = rts_i2c_read_register_u16(i2c, (uint8_t)(0u));"));
        assert!(c99.contains("uint16_t raw_data = _rts_try_raw_data.val.ok;"));
        assert!(c99.contains(".tag = HardwareFault_I2CTimeout, .data.I2CTimeout_val = 72u"));
        assert!(c99.contains(".tag = HardwareFault_OverheatCritical, .data.OverheatCritical_val = current_temp"));
        assert!(c99.contains("rts_pwm_set_duty(pwm, (uint8_t)(100u));"));
    }

    #[test]
    fn test_rts_e0301_type_checker_rejects_incompatible_types() {
        let bad_types_rts = r#"
module test.type_checker;

pub fn broken_types() {
    let bad: f32 = true;
    let bad_math: f32 = 10.0 + "string";
}
"#;
        let (_module_opt, report) = compile_and_check(bad_types_rts, "src/test/type_checker.rts");
        assert_eq!(report.status, "error");
        assert!(report.diagnostics.len() >= 2);
        assert!(report
            .diagnostics
            .iter()
            .all(|d| d.error_code == "RTS-E0301"
                && d.category == DiagnosticCategory::TypeMismatch));
    }

    #[test]
    fn test_rts_e0302_match_exhaustiveness_blocks_missing_enum_variant() {
        let non_exhaustive_rts = r#"
module drone.exhaustiveness;

enum HardwareFault {
    I2CTimeout(u8),
    SensorDisconnected,
    OverheatCritical(f32),
}

pub fn handle_fault(fault: HardwareFault) -> u8 {
    match fault {
        HardwareFault::I2CTimeout(addr) => {
            return addr;
        },
        HardwareFault::SensorDisconnected => {
            return 1;
        },
    }
}
"#;
        let (_module_opt, report) =
            compile_and_check(non_exhaustive_rts, "src/drone/exhaustiveness.rts");
        assert_eq!(report.status, "error");
        assert_eq!(report.diagnostics.len(), 1);
        assert_eq!(report.diagnostics[0].error_code, "RTS-E0302");
        assert_eq!(
            report.diagnostics[0].category,
            DiagnosticCategory::NonExhaustiveMatch
        );
        assert!(report.diagnostics[0]
            .message
            .contains("HardwareFault::OverheatCritical"));
    }

    #[test]
    fn test_native_codegen_v090_exhaustive_match_lowers_to_c99_switch() {
        let thermal_rts = include_str!("../examples/thermal_control.rts");
        let (module_opt, report) =
            compile_and_check(thermal_rts, "examples/thermal_control.rts");
        assert_eq!(report.status, "ok");
        let c99 = codegen_native::NativeCodegen::emit_c99(module_opt.as_ref().unwrap());
        assert!(c99.contains("switch (_rts_match_1.tag)"));
        assert!(c99.contains("case HardwareFault_I2CTimeout:"));
        assert!(c99.contains("const uint8_t addr = _rts_match_1.data.I2CTimeout_val;"));
        assert!(c99.contains("case HardwareFault_SensorDisconnected:"));
        assert!(c99.contains("case HardwareFault_OverheatCritical:"));
        assert!(c99.contains("const float temp = _rts_match_1.data.OverheatCritical_val;"));
    }

    #[test]
    fn test_rts_e0301_return_and_struct_field_type_mismatch() {
        let bad_rts = r#"
module test.return_and_struct_types;

struct SensorConfig {
    target_temp_celsius: f32,
    max_pwm_duty: u8,
}

struct Transform {
    px: f32,
}

struct Velocity {
    vx: f32,
}

enum HardwareFault {
    SensorDisconnected,
}

pub fn bad_types(h_vel: Handle<Velocity>) -> Result<f32, HardwareFault> {
    let cfg = SensorConfig {
        target_temp_celsius: "not_a_float",
        unknown_field: 10,
    };
    let h_trans: Handle<Transform> = h_vel;
    return Ok("wrong_ok_payload");
}
"#;
        let (_module_opt, report) =
            compile_and_check(bad_rts, "src/test/return_and_struct_types.rts");
        assert_eq!(report.status, "error");
        // 1: target_temp_celsius type mismatch, 2: unknown_field, 3: Handle<Transform> = Handle<Velocity>, 4: return Ok("wrong_ok_payload")
        assert_eq!(report.diagnostics.len(), 4);
        for diag in &report.diagnostics {
            assert_eq!(diag.error_code, "RTS-E0301");
            assert_eq!(diag.category, DiagnosticCategory::TypeMismatch);
        }
    }

    #[test]
    fn test_rts_e0302_match_exhaustiveness_on_result_and_option() {
        let bad_match_rts = r#"
module test.result_option_exhaustiveness;

enum HardwareFault {
    SensorDisconnected,
}

pub fn check_matches(res: Result<f32, HardwareFault>, opt: Option<u32>) -> f32 {
    match res {
        Ok(val) => {
            return val;
        },
    }
    match opt {
        Some(v) => {
            return v as f32;
        },
    }
    return 0.0;
}
"#;
        let (_module_opt, report) =
            compile_and_check(bad_match_rts, "src/test/result_option_exhaustiveness.rts");
        assert_eq!(report.status, "error");
        assert_eq!(report.diagnostics.len(), 2);
        assert_eq!(report.diagnostics[0].error_code, "RTS-E0302");
        assert_eq!(
            report.diagnostics[0].category,
            DiagnosticCategory::NonExhaustiveMatch
        );
        assert!(report.diagnostics[0].message.contains("Err(_)"));
        assert_eq!(report.diagnostics[1].error_code, "RTS-E0302");
        assert!(report.diagnostics[1].message.contains("None"));
    }

    #[test]
    fn test_v100_while_loop_and_imports_and_result_match_codegen() {
        let v100_rts = r#"
module drone.v100_release;
import core.hardware;
import core.math;

enum HardwareFault {
    I2CTimeout(u8),
    SensorDisconnected,
}

pub fn read_sensor(raw: u16) -> Result<f32, HardwareFault> {
    if raw == 0xFFFF {
        return Err(HardwareFault::SensorDisconnected);
    }
    return Ok((raw as f32) * 0.0625);
}

pub fn supervise_sensor(max_retries: u32, raw: u16) -> Result<f32, HardwareFault> {
    let mut attempt: u32 = 0;
    while attempt < max_retries {
        attempt = attempt + 1;
    }
    let val: f32 = self::read_sensor(raw)?;
    let probe: Result<f32, HardwareFault> = self::read_sensor(raw);
    match probe {
        Ok(temp) => {
            return Ok(temp + val);
        },
        Err(fault) => {
            return Err(fault);
        },
    }
}
"#;
        let (module_opt, report) = compile_and_check(v100_rts, "src/drone/v100_release.rts");
        assert_eq!(report.status, "ok");
        let module = module_opt.unwrap();
        assert_eq!(module.imports.len(), 2);
        assert_eq!(module.imports[0], vec!["core", "hardware"]);
        assert_eq!(module.imports[1], vec!["core", "math"]);

        let c99 = codegen_native::NativeCodegen::emit_c99(&module);
        assert!(c99.contains("while (attempt < max_retries)"));
        assert!(c99.contains("rts_result_float_HardwareFault_t_t _rts_try_val = drone_v100_release_read_sensor(raw);"));
        assert!(c99.contains("if (_rts_match_1.is_ok)"));
        assert!(c99.contains("const float temp = _rts_match_1.val.ok;"));
        assert!(c99.contains("const HardwareFault_t fault = _rts_match_1.val.err;"));
    }

    #[test]
    fn test_v110_utf8_bom_stripping_in_lexer() {
        let bom_rts = "\u{feff}module test.bom;\npub fn ok_fn() -> u32 { return 42; }\n";
        let (module_opt, report) = compile_and_check(bom_rts, "src/test/bom.rts");
        assert!(module_opt.is_some());
        assert_eq!(report.status, "ok");
    }

    #[test]
    fn test_v110_autonomous_main_entrypoint_and_root_capabilities() {
        let standalone_rts = r#"
module app.standalone;
import core.hardware;
import core.math;

struct Limites {
    max_temp: f32,
}

enum FalhaSensor {
    Offline(u8),
    Critico(f32),
}

pub fn monitorar(
    lim: Limites,
    i2c: cap I2CBus<0x48>,
    cooler: cap PWMPin<4>
) -> Result<f32, FalhaSensor> {
    let bruto: u16 = i2c.read_register_u16(0x00)
        .map_err(|_| FalhaSensor::Offline(0x48))?;
    let temp: f32 = (bruto as f32) * 0.0625;
    if temp > lim.max_temp {
        cooler.set_duty(100);
        return Err(FalhaSensor::Critico(temp));
    }
    cooler.set_duty(50);
    return Ok(temp);
}

pub fn main() -> i32 {
    let lim: Limites = Limites { max_temp: 85.0 };
    let i2c: cap I2CBus<0x48> = I2CBus::new(0x48);
    let cooler: cap PWMPin<4> = PWMPin::new(4);
    let res: Result<f32, FalhaSensor> = self::monitorar(lim, i2c, cooler);
    match res {
        Ok(t) => {
            io::print_f32("Temp: ", t);
            return 0;
        },
        Err(_) => {
            io::println("Fault!");
            return 1;
        },
    }
}
"#;
        let (module_opt, report) = compile_and_check(standalone_rts, "src/app/main.rts");
        assert_eq!(report.status, "ok", "Diagnostics: {:?}", report.diagnostics);
        let c99 = codegen_native::NativeCodegen::emit_c99(module_opt.as_ref().unwrap());
        assert!(c99.contains("rts_i2c_bus_t _i2c_storage = { .device_address = 72u"));
        assert!(c99.contains("rts_pwm_pin_t _cooler_storage = { .channel = 4u"));
        assert!(c99.contains("int main(void) {\n    return (int)app_standalone_main();\n}"));
    }

    #[test]
    fn test_v120_option_codegen_and_break_continue_and_fixed_arrays() {
        let rts = r#"
module app.v120_features;
import core.io;

struct Filtro {
    pesos: [f32; 3],
}

fn buscar_leitura(ativa: bool) -> Option<f32> {
    if ativa {
        return Some(42.5);
    }
    return None;
}

pub fn main() -> i32 {
    let f: Filtro = Filtro { pesos: [1.0, 2.0, 3.0] };
    let local_arr: [f32; 2] = [f.pesos[0], f.pesos[2]];
    let mut i: u32 = 0;
    let mut acc: f32 = 0.0;
    while i < 5 {
        i = i + 1;
        if i == 2 {
            continue;
        }
        if i == 4 {
            break;
        }
        acc = acc + local_arr[0];
    }

    let opt: Option<f32> = self::buscar_leitura(true);
    match opt {
        Some(v) => {
            io::print_f32("Valor=", v + acc);
            return 0;
        },
        None => {
            io::println("Vazio");
            return 1;
        },
    }
}
"#;
        let (module_opt, report) = compile_and_check(rts, "src/v120_features.rts");
        assert_eq!(report.status, "ok", "Diagnostics: {:?}", report.diagnostics);
        let c99 = codegen_native::NativeCodegen::emit_c99(module_opt.as_ref().unwrap());
        assert!(c99.contains("rts_option_float_t;"), "C99 missing Option typedef:\n{}", c99);
        assert!(c99.contains("float pesos[3];"), "C99 missing struct array field:\n{}", c99);
        assert!(c99.contains("float local_arr[2] ="), "C99 missing local array:\n{}", c99);
        assert!(c99.contains("break;"), "C99 missing break");
        assert!(c99.contains("continue;"), "C99 missing continue");
        assert!(c99.contains(".is_some = true"), "C99 missing Some constructor");
        assert!(c99.contains(".is_some = false"), "C99 missing None constructor");
        assert!(c99.contains("if (_rts_match_1.is_some)"), "C99 missing Option match");
    }

    #[test]
    fn test_v120_multi_file_import_resolution_and_cross_module_capabilities() {
        let base = std::env::temp_dir().join("rustts_v120_multifile_test");
        let _ = fs::remove_dir_all(&base);
        let src_dir = base.join("src");
        let sensores_dir = src_dir.join("sensores");
        fs::create_dir_all(&sensores_dir).unwrap();

        fs::write(
            sensores_dir.join("termico.rts"),
            r#"
module sensores.termico;
import core.hardware;

pub fn ler_celsius(i2c: cap I2CBus<0x48>) -> Result<f32, u8> {
    let raw: u16 = i2c.read_register_u16(0x00)?;
    return Ok((raw as f32) * 0.0625);
}
"#,
        )
        .unwrap();

        let main_ok = src_dir.join("main.rts");
        fs::write(
            &main_ok,
            r#"
module app.main;
import core.hardware;
import core.io;
import sensores.termico;

pub fn executar(i2c: cap I2CBus<0x48>) -> Result<f32, u8> {
    let t: f32 = termico::ler_celsius(i2c)?;
    return Ok(t);
}

pub fn main() -> i32 {
    let i2c: cap I2CBus<0x48> = I2CBus::new(0x48);
    let r: Result<f32, u8> = self::executar(i2c);
    match r {
        Ok(v) => {
            io::print_f32("T=", v);
            return 0;
        },
        Err(_) => {
            return 1;
        },
    }
}
"#,
        )
        .unwrap();

        let (mod_ok, rep_ok) = compile_and_check_project(&main_ok);
        assert_eq!(rep_ok.status, "ok", "Diagnostics: {:?}", rep_ok.diagnostics);
        let c99 = codegen_native::NativeCodegen::emit_c99(mod_ok.as_ref().unwrap());
        assert!(c99.contains("app_main_ler_celsius(i2c)"), "Cross-module call prefix mismatch:\n{}", c99);

        // Now omit `i2c` cap in caller signature and verify cross-module RTS-E0403!
        let main_bad = src_dir.join("main_bad.rts");
        fs::write(
            &main_bad,
            r#"
module app.main_bad;
import sensores.termico;

pub fn violacao_cruzada() -> Result<f32, u8> {
    let i2c: cap I2CBus<0x48> = I2CBus::new(0x48);
    let t: f32 = termico::ler_celsius(i2c)?;
    return Ok(t);
}
"#,
        )
        .unwrap();

        let (_mod_bad, rep_bad) = compile_and_check_project(&main_bad);
        assert_eq!(rep_bad.status, "error");
        assert!(
            rep_bad
                .diagnostics
                .iter()
                .any(|d| d.error_code == "RTS-E0403" || d.error_code == "RTS-E0404"),
            "Expected cross-module capability violation, got: {:?}",
            rep_bad.diagnostics
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_rts_e0102_missing_imported_module_on_disk() {
        let base = std::env::temp_dir().join("rustts_v120_missing_import");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let entry = base.join("main.rts");
        fs::write(
            &entry,
            r#"
module app.missing_test;
import sensores.inexistente;

pub fn main() -> i32 {
    return 0;
}
"#,
        )
        .unwrap();

        let (_mod_opt, report) = compile_and_check_project(&entry);
        assert_eq!(report.status, "error");
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.error_code == "RTS-E0102"
                    && d.category == DiagnosticCategory::ModuleResolutionError),
            "Expected RTS-E0102, got: {:?}",
            report.diagnostics
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_v130_extern_c_ffi_capability_guard_and_zero_overhead_stripping() {
        let valid_ffi_rts = r#"
module app.v130_ffi;

extern "C" fn puts(s: str, console: cap GPIOPin<1>) -> i32;
extern "C" fn abs(x: i32) -> i32;

fn saudar(pin: cap GPIOPin<1>) -> i32 {
    let rc: i32 = puts("hello", pin);
    let val: i32 = abs(-42);
    return rc + val;
}
"#;
        let (mod_ok, rep_ok) = compile_and_check(valid_ffi_rts, "src/v130_ffi.rts");
        assert_eq!(rep_ok.status, "ok", "Diagnostics: {:?}", rep_ok.diagnostics);
        let c99 = codegen_native::NativeCodegen::emit_c99(mod_ok.as_ref().unwrap());
        assert!(
            c99.contains("extern int32_t puts(const char* s);"),
            "FFI prototype should strip phantom cap param:\n{}",
            c99
        );
        assert!(
            c99.contains("puts(\"hello\")"),
            "FFI call should strip phantom cap argument:\n{}",
            c99
        );
        assert!(c99.contains("abs((-42u))") || c99.contains("abs("));

        let invalid_ffi_rts = r#"
module app.v130_ffi_bad;

extern "C" fn puts(s: str, console: cap GPIOPin<1>) -> i32;

fn violar(fake_pin: i32) -> i32 {
    let dummy: cap GPIOPin<1> = fake_pin;
    return puts("nope", dummy);
}
"#;
        let (_mod_bad, rep_bad) = compile_and_check(invalid_ffi_rts, "src/v130_ffi_bad.rts");
        assert_eq!(rep_bad.status, "error");
        assert!(
            rep_bad
                .diagnostics
                .iter()
                .any(|d| d.error_code == "RTS-E0403"),
            "Expected RTS-E0403 for unauthorized FFI call, got: {:?}",
            rep_bad.diagnostics
        );
    }

    #[test]
    fn test_v130_struct_impl_methods_and_core_math_stdlib() {
        let rts = r#"
module app.v130;
import core.math;

struct Oscilador {
    freq: f32,
    amp: f32,
}

impl Oscilador {
    pub fn amostrar(self: Oscilador, t: f32) -> f32 {
        return math::lerp(0.0, self.amp, math::abs(math::sin(t * self.freq)));
    }
}

pub fn main() -> i32 {
    let osc: Oscilador = Oscilador { freq: 2.0, amp: 10.0 };
    let v: f32 = osc.amostrar(0.5);
    if v > 0.0 {
        return 0;
    }
    return 1;
}
"#;
        let (mod_ok, report) = compile_and_check(rts, "src/v130_impl.rts");
        assert_eq!(report.status, "ok", "Diagnostics: {:?}", report.diagnostics);
        let c99 = codegen_native::NativeCodegen::emit_c99(mod_ok.as_ref().unwrap());
        assert!(c99.contains("math_lerp(0.0f"), "Missing math_lerp:\n{}", c99);
        assert!(c99.contains("math_abs(math_sin("), "Missing math_abs/math_sin:\n{}", c99);
        assert!(
            c99.contains("app_v130_amostrar(osc, 0.5f)"),
            "Missing impl method call lowering:\n{}",
            c99
        );
    }

    #[test]
    fn test_v140_line_directives_and_c_header_generation() {
        let rts = r#"
module app.v140;

pub fn somar_seguro(a: f32, b: f32) -> f32 {
    let soma: f32 = a + b;
    return soma;
}

fn privada(x: i32) -> i32 {
    return x * 2;
}
"#;
        let (mod_ok, report) = compile_and_check(rts, "src/v140_debug.rts");
        assert_eq!(report.status, "ok", "Diagnostics: {:?}", report.diagnostics);
        let module = mod_ok.as_ref().unwrap();

        let c99 = codegen_native::NativeCodegen::emit_c99(module);
        assert!(
            c99.contains("#line ") && c99.contains("app/v140.rts\""),
            "Missing #line source-level debug directives:\n{}",
            c99
        );

        let header = codegen_native::NativeCodegen::emit_c_header(module);
        assert!(header.contains("#pragma once"), "Missing #pragma once");
        assert!(header.contains("extern \"C\""), "Missing extern \"C\"");
        assert!(
            header.contains("float app_v140_somar_seguro(float a, float b);"),
            "Missing public prototype in C header:\n{}",
            header
        );
        assert!(
            !header.contains("privada"),
            "Private function leaked into public C header:\n{}",
            header
        );
    }

    #[test]
    fn test_v140_vscode_grammar_and_kanori_multi_file_showcase() {
        let grammar_path = Path::new("editors/vscode-rustts/syntaxes/rustts.tmLanguage.json");
        let pkg_path = Path::new("editors/vscode-rustts/package.json");
        assert!(grammar_path.exists(), "VS Code TextMate grammar missing");
        assert!(pkg_path.exists(), "VS Code package.json missing");
        let grammar_str = fs::read_to_string(grammar_path).unwrap();
        assert!(grammar_str.contains("source.rustts"));
        assert!(grammar_str.contains("@[a-zA-Z_]"));

        let kanori_main = Path::new("examples/kanori_zone_sim/src/main.rts");
        assert!(kanori_main.exists(), "KANORI showcase main.rts missing");
        let (mod_ok, report) = compile_and_check_project(kanori_main);
        assert_eq!(
            report.status, "ok",
            "KANORI multi-file showcase diagnostics: {:?}",
            report.diagnostics
        );
        let c99 = codegen_native::NativeCodegen::emit_c99(mod_ok.as_ref().unwrap());
        assert!(c99.contains("kanori_avaliar_setor"));
        assert!(c99.contains("math_sqrt"));
        assert!(c99.contains("int main(void)"));
    }

    #[test]
    fn test_v150_typescript_ergonomics_type_aliases_and_let_inference() {
        let src = r#"
module teste.ergonomia_ts;
import core.io;

@component
struct Telemetria {
    id: uint,
    status: byte,
    ativo: boolean,
    temperatura: number,
    rotulo: string,
}

impl Telemetria {
    @sealed_sig
    pub fn criar(id: int, temp: float, rotulo: string) -> Telemetria {
        return Telemetria {
            id: 42,
            status: 1,
            ativo: true,
            temperatura: temp,
            rotulo: rotulo,
        };
    }

    @sealed_sig
    pub fn ler_temperatura(self: Telemetria) -> number {
        return self.temperatura;
    }
}

pub fn demonstrar_todos_os_aliases(
    pino: uint8,
    leitura_adc: uint16,
    cliques: uint32,
    steam_id: uint64,
    io: cap StdIO
) -> int32 {
    let delta_curto: int8 = -10;
    let offset_mapa: int16 = -512;
    let saldo_conta: int32 = -42;
    let timestamp_epoch: int64 = 1700000000;

    let alt_sbyte: sbyte = -1;
    let alt_short: short = -2;
    let alt_ushort: ushort = 100;
    let alt_long: long = 1000;
    let alt_ulong: ulong = 2000;
    let alt_uintptr: uintptr = 0;

    let indice_buffer: size_t = 0;
    let velocidade_ar: float32 = 343.2;
    let precisao_orbital: float64 = 0.000000125;
    let alt_double: double = 1.5;
    let fisica_rede: fixed32 = 1024;

    let sensor_online: boolean = true;
    let mensagem: string = "Telemetria Validada: ";

    if sensor_online && pino > 0 && indice_buffer == 0 && steam_id > 0 && alt_uintptr == 0 && alt_ulong > 0 {
        let total = (leitura_adc as float32) + velocidade_ar + (precisao_orbital as float32) + (alt_double as float32);
        io::print_f32(mensagem, total);
        return saldo_conta + (delta_curto as int32) + (offset_mapa as int32) + (cliques as int32) + (timestamp_epoch as int32) + (alt_sbyte as int32) + (alt_short as int32) + (alt_ushort as int32) + (alt_long as int32) + fisica_rede;
    }
    return 0;
}

@sealed_sig
pub fn main() -> int {
    // Inferência completa no `let` (estilo TypeScript) sem anotação `: Tipo`
    let contador = 10;
    let delta_negativo = -5;
    let ganho = 2.5;
    let ligado = true;
    let nome = "KANORI-NODE-01";
    let pos = vec3(1.0, 2.0, 3.0);
    let pesos = [1.0, 2.0, 3.0, 4.0];
    let tele = Telemetria::criar(contador, ganho, nome);
    let temp_atual = tele.ler_temperatura();
    let id_sensor = tele.id;

    if ligado && id_sensor > 0 && temp_atual > 0.0 && pos.x > 0.0 && pesos[0] > 0.0 && delta_negativo < 0 {
        return 0;
    }
    return 1;
}
"#;
        let (mod_ok, report) = compile_and_check(src, "src/v150_ergonomics.rts");
        assert_eq!(
            report.status, "ok",
            "v1.5.0 TypeScript ergonomics diagnostics: {:?}",
            report.diagnostics
        );
        let c99 = codegen_native::NativeCodegen::emit_c99(mod_ok.as_ref().unwrap());
        assert!(c99.contains("uint32_t contador = 10u;"));
        assert!(c99.contains("int32_t delta_negativo = (-5);"));
        assert!(c99.contains("float ganho = 2.5f;"));
        assert!(c99.contains("bool ligado = true;"));
        assert!(c99.contains("const char* nome = \"KANORI-NODE-01\";"));
        assert!(c99.contains("rts_vec3_t pos = (rts_vec3_t){ 1.0f, 2.0f, 3.0f };"));
        assert!(c99.contains("float pesos[4] = { 1.0f, 2.0f, 3.0f, 4.0f };"));
        assert!(c99.contains("Telemetria_t tele = teste_ergonomia_ts_criar("));
        assert!(c99.contains("float temp_atual = teste_ergonomia_ts_ler_temperatura(tele);"));
        assert!(c99.contains("uint32_t id_sensor = tele.id;"));
        assert!(c99.contains("int8_t delta_curto = (-10);"));
        assert!(c99.contains("int16_t offset_mapa = (-512);"));
        assert!(c99.contains("int64_t timestamp_epoch = 1700000000u;"));
        assert!(c99.contains("size_t indice_buffer = 0u;"));
        assert!(c99.contains("double precisao_orbital = "));
    }

    #[test]
    fn test_v160_mlir_ssa_codegen_soa_scf_and_capabilities() {
        let src = r#"
module sim.mlir_physics;

@component
struct Position {
    px: f32,
    py: f32,
}

@component
struct Velocity {
    vx: f32,
    vy: f32,
}

struct HitEvent {
    entity_idx: u32,
    impact_speed: f32,
}

@system(stage = "FixedUpdate")
pub fn step_physics(
    pos: cap MutColumn<Position>,
    vel: cap ReadColumn<Velocity>,
    hits: cap FrameArena<HitEvent>,
    time: cap TimeStep
) {
    let dt = time.fixed_delta;
    let count = pos.len();

    for i in 0..count {
        let ny = pos[i].py + (vel[i].vy * dt);
        pos[i].py = ny;
        if ny < 0.0 {
            hits.push(HitEvent { entity_idx: i as u32, impact_speed: vel[i].vy });
        }
    }
}
"#;
        let (mod_ok, report) = compile_and_check(src, "src/v160_mlir_physics.rts");
        assert_eq!(
            report.status, "ok",
            "v1.6.0 MLIR physics diagnostics: {:?}",
            report.diagnostics
        );
        let mlir = codegen_mlir::MlirCodegen::emit_mlir(mod_ok.as_ref().unwrap());
        assert!(mlir.contains("module @sim_mlir_physics attributes"));
        assert!(mlir.contains("rts.soa_alignment = 64 : i64"));
        assert!(mlir.contains(
            "%pos: memref<?xf32, strided<[1]>> {rts.cap = \"MutColumn<Position>\", rts.access = \"read_write\", llvm.noalias, llvm.align = 64 : i64}"
        ));
        assert!(mlir.contains(
            "%vel: memref<?xf32, strided<[1]>> {rts.cap = \"ReadColumn<Velocity>\", rts.access = \"read_only\", llvm.noalias, llvm.align = 64 : i64}"
        ));
        assert!(mlir.contains("rts.arena_rank = 1 : i32"));
        assert!(mlir.contains("scf.for %i ="));
        assert!(mlir.contains("{rts.simd_tile = 256 : i32, rts.vectorize_width = 8 : i32}"));
        assert!(mlir.contains("memref.load %pos[%i] {rts.field = \"py\", rts.aligned = 64 : i64}"));
        assert!(mlir.contains("arith.mulf"));
        assert!(mlir.contains("arith.addf"));
        assert!(mlir.contains("memref.store"));
        assert!(mlir.contains("scf.if"));
        assert!(mlir.contains("\"rts.arena_push\""));
    }

    #[test]
    fn test_v160_mlir_hardware_and_ffi_capabilities() {
        let src = r#"
module hw.mlir_driver;
import core.hardware;

extern "C" fn puts(msg: string, console: cap StdIO) -> int;

pub fn monitor_bus(i2c: cap I2CBus<0x48>, pwm: cap PWMPin<0>, console: cap StdIO) -> int {
    puts("Iniciando leitura MLIR I2C", console);
    let mut tentativas: int = 0;
    while tentativas < 3 {
        pwm.set_duty(80);
        tentativas = tentativas + 1;
    }
    return tentativas;
}
"#;
        let (mod_ok, report) = compile_and_check(src, "src/v160_mlir_hw.rts");
        assert_eq!(
            report.status, "ok",
            "v1.6.0 MLIR hardware diagnostics: {:?}",
            report.diagnostics
        );
        let mlir = codegen_mlir::MlirCodegen::emit_mlir(mod_ok.as_ref().unwrap());
        assert!(mlir.contains(
            "func.func private @puts(!rts.str) -> i32 attributes { llvm.emit_c_interface, rts.ffi_abi = \"C\", rts.required_caps = [\"StdIO\"] }"
        ));
        assert!(mlir.contains("func.call @puts("));
        assert!(mlir.contains("scf.while : () -> ()"));
        assert!(mlir.contains("scf.condition("));
        assert!(mlir.contains("\"rts.hw_call\"(%pwm"));
        assert!(mlir.contains("arith.addi"));
    }

    #[test]
    fn test_v170_llvm_ir_direct_codegen_soa_and_fast_math_vectorization() {
        let src = r#"
@component
struct Transform {
    pos_x: f32,
    pos_y: f32,
    vel_x: f32,
    vel_y: f32
}

@parallel_system
fn integrate_velocity(
    t: cap MutColumn<Transform>,
    dt: cap TimeStep
) {
    let dt_val: f32 = dt.fixed_delta;
    let count: usize = t.len();
    for i in 0..count {
        t[i].pos_x = math::lerp(t[i].pos_x, t[i].vel_x, dt_val);
        t[i].pos_y = t[i].pos_y + t[i].vel_y * dt_val;
    }
}
"#;
        let (module_opt, report) = compile_and_check(src, "test_v170_soa.rts");
        assert_eq!(report.status, "ok", "{}", report.to_human_terminal());
        let module = module_opt.expect("Valid module AST");
        let ir = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&module);
        assert!(ir.contains("target datalayout ="));
        assert!(ir.contains("target triple ="));
        assert!(ir.contains("%Transform_t = type { float, float, float, float }"));
        assert!(ir.contains("%Transform_soa_column_t = type { ptr, ptr, ptr, ptr, ptr, i64, i64 }"));
        assert!(ir.contains("define dso_local void @root_integrate_velocity("));
        assert!(ir.contains("ptr noalias nocapture noundef align 64 %arg_t"));
        assert!(ir.contains("call fast float @llvm.fmuladd.f32("));
        assert!(ir.contains("fmul fast float"));
        assert!(ir.contains("fadd fast float"));
        assert!(ir.contains("!llvm.loop !0"));
        assert!(ir.contains("!\"llvm.loop.vectorize.enable\", i1 true"));
        assert!(ir.contains("!\"llvm.loop.vectorize.width\", i32 8"));
    }

    #[test]
    fn test_v170_llvm_ir_ffi_intrinsics_and_executable_main() {
        let src = r#"
extern "C" fn puts(msg: string, io: cap StdIO) -> int;

fn somar_quadrado(x: float, bias: float) -> float {
    let r = math::sqrt(x * x) + bias;
    return r;
}

fn main(io: cap StdIO) -> i32 {
    let v = somar_quadrado(9.0, 2.5);
    if v > 10.0 {
        let _rc = puts("RustTS v1.7.0 Direct LLVM IR Backend OK!", io);
    }
    return 0;
}
"#;
        let (module_opt, report) = compile_and_check(src, "test_v170_main.rts");
        assert_eq!(report.status, "ok", "{}", report.to_human_terminal());
        let module = module_opt.expect("Valid module AST");
        let ir = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&module);
        assert!(ir.contains("declare i32 @puts(ptr)"));
        assert!(ir.contains("define dso_local float @root_somar_quadrado(float %arg_x, float %arg_bias)"));
        assert!(ir.contains("call fast float @llvm.sqrt.f32("));
        assert!(ir.contains("define dso_local i32 @main()"));
        assert!(ir.contains("call i32 @puts(ptr @.str.4)"));
    }

    #[test]
    fn test_v180_gpu_sema_blocks_forbidden_cap_invalid_shader_layout_and_recursion() {
        let src = r#"
@shader_shared
struct BadGpuUniform {
    label: string,
    prec: f64
}

@gpu_kernel
fn bad_kernel(
    io: cap StdIO,
    x: f32
) -> f32 {
    io::println("forbidden host call on GPU");
    return bad_kernel(io, x - 1.0);
}
"#;
        let (_module_opt, report) = compile_and_check(src, "test_v180_gpu_sema.rts");
        assert_eq!(report.status, "error");
        let codes: Vec<&str> = report
            .diagnostics
            .iter()
            .map(|d| d.error_code.as_str())
            .collect();
        assert!(
            codes.contains(&"RTS-E0601"),
            "Expected RTS-E0601 (GpuForbiddenCapability), got {:?}",
            codes
        );
        assert!(
            codes.contains(&"RTS-E0602"),
            "Expected RTS-E0602 (GpuLayoutAlignmentViolation), got {:?}",
            codes
        );
        assert!(
            codes.contains(&"RTS-E0603"),
            "Expected RTS-E0603 (GpuRecursionOrDynamicEscape), got {:?}",
            codes
        );
    }

    #[test]
    fn test_v180_wgsl_compute_shader_codegen_storage_buffers_and_workgroup() {
        let src = r#"
@shader_shared
struct Particle {
    pos_x: f32,
    pos_y: f32,
    vel_x: f32,
    vel_y: f32
}

@gpu_kernel
pub fn simulate_particles(
    particles: cap MutColumn<Particle>,
    dt: cap TimeStep
) {
    let dt_val: f32 = dt.fixed_delta;
    let count: usize = particles.len();
    for i in 0..count {
        particles[i].pos_x = math::lerp(particles[i].pos_x, particles[i].vel_x, dt_val);
        particles[i].pos_y = particles[i].pos_y + particles[i].vel_y * dt_val;
    }
}
"#;
        let (module_opt, report) = compile_and_check(src, "test_v180_wgsl.rts");
        assert_eq!(report.status, "ok", "{}", report.to_human_terminal());
        let module = module_opt.expect("Valid module AST");
        let wgsl = codegen_gpu::GpuCodegen::emit_wgsl(&module);
        assert!(wgsl.contains("struct Particle {"));
        assert!(wgsl.contains("@group(0) @binding(0) var<storage, read_write> particles: array<Particle>;"));
        assert!(wgsl.contains("@group(0) @binding(1) var<uniform> dt: RtsTimeStep;"));
        assert!(wgsl.contains("@compute @workgroup_size(64, 1, 1)"));
        assert!(wgsl.contains("fn simulate_particles(@builtin(global_invocation_id) global_id: vec3<u32>)"));
        assert!(wgsl.contains("arrayLength(&particles)"));
        assert!(wgsl.contains("let i: u32 = global_id.x;"));
        assert!(wgsl.contains("mix(particles[i].pos_x, particles[i].vel_x, dt_val)"));
    }

    #[test]
    fn test_v180_spirv_asm_and_binary_magic_word_codegen() {
        let src = r#"
@shader_shared
struct Particle {
    pos_x: f32,
    pos_y: f32,
    vel_x: f32,
    vel_y: f32
}

@gpu_kernel
pub fn simulate_particles(
    particles: cap MutColumn<Particle>,
    dt: cap TimeStep
) {
    let dt_val: f32 = dt.fixed_delta;
    let count: usize = particles.len();
    for i in 0..count {
        particles[i].pos_x = math::lerp(particles[i].pos_x, particles[i].vel_x, dt_val);
        particles[i].pos_y = particles[i].pos_y + particles[i].vel_y * dt_val;
    }
}
"#;
        let (module_opt, report) = compile_and_check(src, "test_v180_spirv.rts");
        assert_eq!(report.status, "ok", "{}", report.to_human_terminal());
        let module = module_opt.expect("Valid module AST");

        let spvasm = codegen_gpu::GpuCodegen::emit_spirv_asm(&module);
        assert!(spvasm.contains("OpCapability Shader"));
        assert!(spvasm.contains("OpMemoryModel Logical GLSL450"));
        assert!(spvasm.contains("OpEntryPoint GLCompute %simulate_particles \"simulate_particles\" %gl_GlobalInvocationID"));
        assert!(spvasm.contains("OpExecutionMode %simulate_particles LocalSize 64 1 1"));
        assert!(spvasm.contains("OpDecorate %var_particles DescriptorSet 0"));
        assert!(spvasm.contains("OpDecorate %var_particles Binding 0"));
        assert!(spvasm.contains("OpExtInst %float %glsl450 FMix"));
        assert!(spvasm.contains("OpFMul %float"));
        assert!(spvasm.contains("OpFAdd %float"));

        let spv_bin = codegen_gpu::GpuCodegen::emit_spirv_binary(&module);
        assert!(spv_bin.len() >= 20 && spv_bin.len() % 4 == 0);
        let magic = u32::from_le_bytes([spv_bin[0], spv_bin[1], spv_bin[2], spv_bin[3]]);
        let version = u32::from_le_bytes([spv_bin[4], spv_bin[5], spv_bin[6], spv_bin[7]]);
        let generator = u32::from_le_bytes([spv_bin[8], spv_bin[9], spv_bin[10], spv_bin[11]]);
        assert_eq!(magic, 0x0723_0203);
        assert_eq!(version, 0x0001_0500);
        assert_eq!(generator, 0x5254_5343);
    }

    #[test]
    fn test_v210_graphics_vertex_and_fragment_shader_spirv_and_wgsl() {
        let src = r#"
module gpu.graphics;

struct Vec2 { x: float, y: float }
struct Vec4 { x: float, y: float, z: float, w: float }

@vertex_shader
pub fn vs_main(pos: Vec2) -> Vec4 {
    return Vec4 { x: pos.x, y: pos.y, z: 0.0, w: 1.0 };
}

@fragment_shader
pub fn fs_main(uv: Vec2) -> Vec4 {
    return Vec4 { x: uv.x, y: uv.y, z: 0.5, w: 1.0 };
}
"#;
        let (module_opt, report) = compile_and_check(src, "test_v210_graphics.rts");
        assert_eq!(report.status, "ok", "{}", report.to_human_terminal());
        let module = module_opt.unwrap();

        let wgsl = codegen_gpu::GpuCodegen::emit_wgsl(&module);
        assert!(wgsl.contains("@vertex"));
        assert!(wgsl.contains("fn vs_main("));
        assert!(wgsl.contains("@fragment"));
        assert!(wgsl.contains("fn fs_main("));

        let vs_spv = codegen_gpu::GpuCodegen::emit_spirv_vertex(&module);
        assert!(vs_spv.len() >= 20 && vs_spv.len() % 4 == 0);
        assert_eq!(
            u32::from_le_bytes([vs_spv[0], vs_spv[1], vs_spv[2], vs_spv[3]]),
            0x0723_0203
        );

        // Regressao Bug 2: parametro `pos: Vec4` (TypeExpr::Named("Vec4")) em @vertex_shader
        // deve emitir OpTypePointer Input %vec4, nunca escalar float.
        let src_vec4 = r#"
module gpu.graphics_vec4;
struct Vec4 { x: float, y: float, z: float, w: float }
@vertex_shader
pub fn vs_main(pos: Vec4) -> Vec4 {
    return Vec4 { x: pos.x, y: pos.y, z: pos.z, w: pos.w };
}
"#;
        let (m4_opt, rep4) = compile_and_check(src_vec4, "test_v210_vec4.rts");
        assert_eq!(rep4.status, "ok", "{}", rep4.to_human_terminal());
        let vs4_spv = codegen_gpu::GpuCodegen::emit_spirv_vertex(&m4_opt.unwrap());
        let words: Vec<u32> = vs4_spv
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        // Verifica que existe OpTypeVector %float 4 (opcode 23, word_count 4) e OpTypePointer Input %v4 (opcode 32, storage 1)
        let mut i = 5usize;
        let mut ty_v4_id = 0u32;
        let mut ptr_in_v4_id = 0u32;
        let mut var_in_uses_v4 = false;
        while i < words.len() {
            let wc = (words[i] >> 16) as usize;
            let op = (words[i] & 0xFFFF) as u16;
            if wc == 0 || i + wc > words.len() {
                break;
            }
            if op == 23 && wc == 4 && words[i + 3] == 4 {
                ty_v4_id = words[i + 1];
            } else if op == 32 && wc == 4 && words[i + 2] == 1 && words[i + 3] == ty_v4_id {
                ptr_in_v4_id = words[i + 1];
            } else if op == 59 && wc == 4 && words[i + 3] == 1 && words[i + 1] == ptr_in_v4_id {
                var_in_uses_v4 = true;
            }
            i += wc;
        }
        assert!(
            var_in_uses_v4,
            "Input variable for Named Vec4 must use OpTypePointer Input vec4"
        );

        let fs_spv = codegen_gpu::GpuCodegen::emit_spirv_fragment(&module);
        assert!(fs_spv.len() >= 20 && fs_spv.len() % 4 == 0);
        assert_eq!(
            u32::from_le_bytes([fs_spv[0], fs_spv[1], fs_spv[2], fs_spv[3]]),
            0x0723_0203
        );
    }

    #[test]
    fn test_v190_wasi_sema_rts_e0701_blocks_open_sig_and_hardware_caps_in_sandbox() {
        let src = r#"
module sandbox.plugin;

@open_sig
pub fn untrusted_plugin_entry(
    i2c: cap I2CBus<0x48>,
    x: f32
) -> f32 {
    return x + 1.0;
}
"#;
        let (_module_opt, report) = compile_and_check(src, "test_v190_wasi_sema.rts");
        assert_eq!(report.status, "error");
        let e0701_count = report
            .diagnostics
            .iter()
            .filter(|d| d.error_code == "RTS-E0701")
            .count();
        assert!(
            e0701_count >= 2,
            "Expected at least 2 RTS-E0701 diagnostics (@open_sig + I2CBus in sandbox), got {:?}",
            report.diagnostics
        );
    }

    #[test]
    fn test_v190_wasi_wat_codegen_fuel_metering_on_fn_and_loops() {
        let src = r#"
module sandbox.rules;

@sealed_sig
pub fn avaliar_regra_mod(
    io: cap StdIO,
    iteracoes: i32,
    ganho: f32
) -> f32 {
    let mut acc: f32 = 0.0;
    let mut i: i32 = 0;
    while i < iteracoes {
        acc = acc + ganho;
        i = i + 1;
    }
    return acc;
}
"#;
        let (module_opt, report) = compile_and_check(src, "test_v190_wat.rts");
        assert_eq!(report.status, "ok", "{}", report.to_human_terminal());
        let module = module_opt.expect("Valid module AST");
        let wat = codegen_wasi::WasiCodegen::emit_wat(&module, 50_000);
        assert!(wat.contains("(import \"wasi_snapshot_preview1\" \"fd_write\""));
        assert!(!wat.contains("clock_time_get"));
        assert!(wat.contains("(global $__rts_fuel (mut i64) (i64.const 50000))"));
        assert!(wat.contains("(func $rts_set_fuel (export \"rts_set_fuel\")"));
        assert!(wat.contains("(func $rts_get_fuel (export \"rts_get_fuel\")"));
        assert!(wat.contains("(func $avaliar_regra_mod (export \"avaliar_regra_mod\")"));
        assert!(wat.contains("(global.set $__rts_fuel (i64.sub (global.get $__rts_fuel)"));
        assert!(wat.contains("(if (i64.lt_s (global.get $__rts_fuel) (i64.const 0))"));
        assert!(wat.contains("(then (unreachable))"));
    }

    #[test]
    fn test_v190_wasm_binary_magic_header_and_leb128_sections() {
        let src = r#"
module sandbox.sim;

@sealed_sig
pub fn step_agent(clock: cap MonotonicClock, dose_inicial: f32, ganho: f32, ticks: i32) -> i32 {
    let mut acumulado: f32 = dose_inicial;
    let mut passo: i32 = 0;
    while passo < ticks {
        acumulado = acumulado + ganho;
        passo = passo + 1;
        if acumulado > 300.0 {
            return 1;
        }
    }
    return 0;
}
"#;
        let (module_opt, report) = compile_and_check(src, "test_v190_wasm.rts");
        assert_eq!(report.status, "ok", "{}", report.to_human_terminal());
        let module = module_opt.expect("Valid module AST");
        let wasm = codegen_wasi::WasiCodegen::emit_wasm_binary(&module, 100_000);
        assert!(wasm.len() >= 100);
        assert_eq!(&wasm[0..4], &[0x00, 0x61, 0x73, 0x6D]); // "\0asm"
        assert_eq!(&wasm[4..8], &[0x01, 0x00, 0x00, 0x00]); // version 1
        // Verifica assinatura binária real na Type Section: func (f32, f32, i32) -> (i32)
        let expected_sig = [0x60, 0x03, 0x7D, 0x7D, 0x7F, 0x01, 0x7F];
        assert!(
            wasm.windows(expected_sig.len())
                .any(|w| w == expected_sig),
            "Type Section do .wasm deve conter a assinatura real (f32, f32, i32) -> i32"
        );
        // Verifica opcodes reais do loop e aritmética f32/i32 na Code Section
        assert!(wasm.contains(&0x92)); // f32.add
        assert!(wasm.contains(&0x5E)); // f32.gt
        assert!(wasm.contains(&0x48)); // i32.lt_s
    }

    #[test]
    fn test_v200_kanori_heterogeneous_cpu_llvm_gpu_wgsl_spirv_and_wasi_showcase() {
        let entry_path = Path::new("examples/kanori_gpu_wasi_sim/src/main.rts");
        let (module_opt, report) = compile_and_check_project(entry_path);
        assert_eq!(report.status, "ok", "{}", report.to_human_terminal());
        let module = module_opt.expect("Valid heterogeneous KANORI v2.0.0 module");

        // 1. Native C99 + AVX2
        let c99 = codegen_native::NativeCodegen::emit_c99(&module);
        assert!(c99.contains("kanori_heterogeneous_calcular_dose_particula"));
        assert!(c99.contains("kanori_heterogeneous_decidir_evacuacao_agente"));

        // 2. MLIR SSA Dialect
        let mlir = codegen_mlir::MlirCodegen::emit_mlir(&module);
        assert!(mlir.contains("func.func public @kanori_heterogeneous_calcular_dose_particula"));
        assert!(mlir.contains("func.func public @kanori_heterogeneous_step_radiation_field"));

        // 3. Direct LLVM IR (.ll)
        let llvm_ir = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&module);
        assert!(llvm_ir.contains("%RadiationParticle_t = type { float, float, float, float, float }"));
        assert!(llvm_ir.contains("define dso_local float @kanori_heterogeneous_calcular_dose_particula"));
        assert!(llvm_ir.contains("define dso_local i32 @main()"));

        // 4. WebGPU WGSL Compute Shader
        let wgsl = codegen_gpu::GpuCodegen::emit_wgsl(&module);
        assert!(wgsl.contains("@compute @workgroup_size(64, 1, 1)"));
        assert!(wgsl.contains("fn step_radiation_field(@builtin(global_invocation_id) global_id: vec3<u32>)"));
        assert!(wgsl.contains("var<storage, read_write> particles: array<RadiationParticle>;"));

        // 5. Vulkan / DX12 SPIR-V 1.5 (.spvasm & .spv binary)
        let spvasm = codegen_gpu::GpuCodegen::emit_spirv_asm(&module);
        assert!(spvasm.contains("OpEntryPoint GLCompute %step_radiation_field"));
        let spv_bin = codegen_gpu::GpuCodegen::emit_spirv_binary(&module);
        assert_eq!(&spv_bin[0..4], &0x0723_0203u32.to_le_bytes());

        // 6. WASI Deterministic Fuel-Metered Sandbox (.wat & .wasm binary)
        let wat = codegen_wasi::WasiCodegen::emit_wat(&module, 75_000);
        assert!(wat.contains("(global $__rts_fuel (mut i64) (i64.const 75000))"));
        assert!(wat.contains("(func $decidir_evacuacao_agente (export \"decidir_evacuacao_agente\")"));
        let wasm_bin = codegen_wasi::WasiCodegen::emit_wasm_binary(&module, 75_000);
        assert_eq!(&wasm_bin[0..4], &[0x00, 0x61, 0x73, 0x6D]);
        let expected_agent_sig = [0x60, 0x03, 0x7D, 0x7D, 0x7F, 0x01, 0x7F];
        assert!(
            wasm_bin
                .windows(expected_agent_sig.len())
                .any(|w| w == expected_agent_sig),
            "O binário .wasm de kanori_gpu_wasi_sim deve codificar (f32, f32, i32) -> i32 para decidir_evacuacao_agente"
        );
    }

    #[test]
    fn test_v200_immutable_let_reassignment_blocked_by_sema() {
        let src = r#"
module safety.immutability;

@sealed_sig
pub fn tentar_mutar_let_imutavel(dose_inicial: f32) -> f32 {
    let acumulado: f32 = dose_inicial;
    acumulado = acumulado + 10.0;
    return acumulado;
}
"#;
        let (_module_opt, report) = compile_and_check(src, "test_immutable_let.rts");
        assert_eq!(report.status, "error");
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.error_code == "RTS-E0405" && d.message.contains("Cannot reassign immutable local variable 'acumulado'")),
            "Esperado erro RTS-E0405 ao reatribuir variável local declarada sem 'mut'"
        );
    }

    #[test]
    fn test_v200_compiler_version_and_full_diagnostic_taxonomy_homologation() {
        assert_eq!(diagnostics::COMPILER_VERSION, "2.5.0-rts");
        let ok_report = diagnostics::CompilerDiagnosticsReport::ok();
        assert_eq!(ok_report.compiler_version, "2.5.0-rts");
        assert_eq!(ok_report.status, "ok");
    }

    #[test]
    fn test_v210_fase1_const_bitwise_compound_ifexpr_and_dual_codegen() {
        let src = r#"
module systems.framebuffer_core;

const MAX_NATIVE_WIDTH: i32 = 1920;
pub const PIXEL_COUNT: i32 = MAX_NATIVE_WIDTH * 1080;
const COLOR_MASK: u32 = (1 << 8) | 0x0F;
const PALETTE: [u32; 4] = [0xFF0000FF, 0x00FF00FF, 0x0000FFFF, 0xFFFFFFFF];

@sealed_sig
pub fn mix_pixel(raw: u32, idx: i32, boost: bool) -> u32 {
    let mut acc: u32 = raw & COLOR_MASK;
    acc |= (PALETTE[idx % 4] >> 24) & 0xFF;
    acc ^= ~0x0F;
    acc <<= 1;
    acc += 4;
    acc -= 2;
    let delta: u32 = if boost { acc + 10 } else if idx > 1 { acc } else { 0 };
    return delta;
}
"#;
        let (module_opt, report) = compile_and_check(src, "test_v210_fase1.rts");
        assert_eq!(
            report.status, "ok",
            "Diagnósticos inesperados: {:?}",
            report.diagnostics
        );
        let module = module_opt.expect("AST válida");

        // 1. Native C99 backend
        let c99 = codegen_native::NativeCodegen::emit_c99(&module);
        assert!(c99.contains("RTS_UNUSED static const int32_t MAX_NATIVE_WIDTH = 1920u;"));
        assert!(c99.contains("RTS_UNUSED static const int32_t PIXEL_COUNT = 2073600u;"));
        assert!(c99.contains("RTS_UNUSED static const uint32_t COLOR_MASK = 271u;"));
        assert!(c99.contains("RTS_UNUSED static const uint32_t PALETTE[4] = { 4278190335u, 16711935u, 65535u, 4294967295u };"));
        assert!(c99.contains("(~15u)"));
        assert!(c99.contains("? ("));

        // 2. Direct LLVM IR backend
        let llvm_ir = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&module);
        assert!(llvm_ir.contains("@PALETTE = internal constant [4 x i32]"));
        assert!(llvm_ir.contains("getelementptr inbounds [4 x i32], ptr @PALETTE"));
        assert!(llvm_ir.contains("xor i32"));
        assert!(llvm_ir.contains("lshr i32"));
        assert!(llvm_ir.contains("shl i32"));
        assert!(llvm_ir.contains("ifexpr.then."));
        assert!(llvm_ir.contains("ifexpr.else."));

        // 3. Formal GBNF includes Fase 1 productions
        let gbnf = gbnf_exporter::export_rustts_gbnf();
        assert!(gbnf.contains("const-decl"));
        assert!(gbnf.contains("if-expr"));
        assert!(gbnf.contains("\"<<=\""));
        assert!(gbnf.contains("\"|=\""));
    }

    #[test]
    fn test_v210_fase1_const_immutability_and_bitwise_type_guards() {
        // 1. Reatribuir `const` deve emitir RTS-E0405
        let src_const_mut = r#"
module safety.const_mut;

const LIMIT: i32 = 64;

@sealed_sig
pub fn fail_reassign_const() -> i32 {
    LIMIT += 1;
    return LIMIT;
}
"#;
        let (_m1, rep1) = compile_and_check(src_const_mut, "test_const_mut.rts");
        assert_eq!(rep1.status, "error");
        assert!(
            rep1.diagnostics.iter().any(|d| d.error_code == "RTS-E0405"),
            "Esperado RTS-E0405 ao mutar const LIMIT: {:?}",
            rep1.diagnostics
        );

        // 2. Operação bitwise com float deve emitir RTS-E0301
        let src_float_bit = r#"
module safety.float_bitwise;

@sealed_sig
pub fn fail_float_shift(x: f32) -> f32 {
    let y: f32 = x << 2;
    return y;
}
"#;
        let (_m2, rep2) = compile_and_check(src_float_bit, "test_float_bit.rts");
        assert_eq!(rep2.status, "error");
        assert!(
            rep2.diagnostics.iter().any(|d| d.error_code == "RTS-E0301"),
            "Esperado RTS-E0301 ao aplicar '<<' em f32: {:?}",
            rep2.diagnostics
        );

        // 3. Bitwise NOT `~` em float deve emitir RTS-E0301
        let src_float_not = r#"
module safety.float_bitnot;

@sealed_sig
pub fn fail_float_bitnot(x: f32) -> f32 {
    return ~x;
}
"#;
        let (_m3, rep3) = compile_and_check(src_float_not, "test_float_bitnot.rts");
        assert_eq!(rep3.status, "error");
        assert!(
            rep3.diagnostics.iter().any(|d| d.error_code == "RTS-E0301"),
            "Esperado RTS-E0301 ao aplicar '~' em f32: {:?}",
            rep3.diagnostics
        );
    }

    #[test]
    fn test_v210_fase1_ifexpr_type_guards_and_nested_generics_parsing() {
        // 1. Nested generics `Option<Handle<Entity>>` must not collide with `>>` token
        let src_ok = r#"
module parser.nested_generics;

struct Entity {
    id: u32,
}

@sealed_sig
pub fn check_entity(ent: Option<Handle<Entity>>, mask: u32) -> u32 {
    let high: u32 = mask >> 8;
    let out: u32 = if high > 0 { high } else { 0 };
    return out;
}
"#;
        let (_m_ok, rep_ok) = compile_and_check(src_ok, "test_nested_generics.rts");
        assert_eq!(
            rep_ok.status, "ok",
            "Generics aninhados Option<Handle<Entity>> falharam: {:?}",
            rep_ok.diagnostics
        );

        // 2. IfExpr com condição não-booleana deve emitir RTS-E0301
        let src_bad_cond = r#"
module safety.ifexpr_cond;

@sealed_sig
pub fn bad_cond(x: i32) -> i32 {
    return if x { 1 } else { 2 };
}
"#;
        let (_m_bad1, rep_bad1) = compile_and_check(src_bad_cond, "test_ifexpr_cond.rts");
        assert_eq!(rep_bad1.status, "error");
        assert!(
            rep_bad1.diagnostics.iter().any(|d| d.error_code == "RTS-E0301"),
            "Esperado RTS-E0301 para condição inteira em IfExpr"
        );

        // 3. IfExpr com ramos incompatíveis deve emitir RTS-E0301
        let src_bad_branches = r#"
module safety.ifexpr_branches;

@sealed_sig
pub fn bad_branches(flag: bool) -> i32 {
    return if flag { 1 } else { false };
}
"#;
        let (_m_bad2, rep_bad2) = compile_and_check(src_bad_branches, "test_ifexpr_branches.rts");
        assert_eq!(rep_bad2.status, "error");
        assert!(
            rep_bad2.diagnostics.iter().any(|d| d.error_code == "RTS-E0301"),
            "Esperado RTS-E0301 para ramos incompatíveis em IfExpr"
        );
    }

    #[test]
    fn test_37_bitwise_modulo_and_compound_assign_codegen() {
        let source = r#"
module engine.color;
import core.math;

@sealed_sig
pub fn scale_argb(col: uint, factor: float, green_tint: boolean) -> uint {
    let f = math::clamp(factor, 0.0, 1.3);
    let g_mult = if green_tint { f * 1.45 } else { f };
    let b_mult = if green_tint { f * 0.65 } else { f };

    let mut mask: uint = 0xFF000000;
    let r = (math::clamp((((col >> 16) & 255) as float) * f, 0.0, 255.0) as uint) << 16;
    let g = (math::clamp((((col >> 8) & 255) as float) * g_mult, 0.0, 255.0) as uint) << 8;
    let b = (math::clamp(((col & 255) as float) * b_mult, 0.0, 255.0) as uint) % 256;

    mask |= r;
    mask |= g;
    mask |= b;
    return mask;
}
"#;

        let (ast_opt, report) = compile_and_check(source, "test_37_scale_argb.rts");
        assert_eq!(
            report.status, "ok",
            "Falha ao validar bitwise, % e if-expr: {:?}",
            report.diagnostics
        );
        let ast = ast_opt.expect("AST válida");

        // 1. Verifica emissão no backend C99 nativo
        let c99_code = codegen_native::NativeCodegen::emit_c99(&ast);
        assert!(c99_code.contains(">> 16u"));
        assert!(c99_code.contains("<< 16u"));
        assert!(c99_code.contains("% 256u"));
        assert!(c99_code.contains("?"));

        // 2. Verifica emissão direta no backend LLVM IR (Zero C)
        let llvm_ir = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&ast);
        assert!(llvm_ir.contains("lshr i32"));
        assert!(llvm_ir.contains("shl i32"));
        assert!(llvm_ir.contains("and i32"));
        assert!(llvm_ir.contains("or i32"));
        assert!(llvm_ir.contains("urem i32"));
        assert!(llvm_ir.contains("select i1"));
    }

    #[test]
    fn test_38_module_level_const_scalar_and_fixed_array() {
        let source = r#"
module game.constants;

const MAX_NATIVE_WIDTH: usize = 3840;
const KRASTOV_SAVE_MAGIC: uint = 0x5A505356;
const MOD_COSTS: [uint; 4] = [100, 250, 500, 1000];

@sealed_sig
pub fn verificar_cabecalho(magic: uint, nivel: usize) -> uint {
    if magic == KRASTOV_SAVE_MAGIC && MAX_NATIVE_WIDTH == 3840 {
        return MOD_COSTS[nivel];
    }
    return 0;
}
"#;

        let (ast_opt, report) = compile_and_check(source, "test_38_constants.rts");
        assert_eq!(
            report.status, "ok",
            "Constantes de módulo devem compilar sem erro: {:?}",
            report.diagnostics
        );
        let ast = ast_opt.expect("AST válida");
        let llvm_ir = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&ast);
        assert!(llvm_ir.contains("@MAX_NATIVE_WIDTH = internal constant i64 3840"));
        assert!(llvm_ir.contains("@KRASTOV_SAVE_MAGIC = internal constant i32 1515213654"));
        assert!(llvm_ir.contains("@MOD_COSTS = internal constant [4 x i32]"));
    }

    #[test]
    fn test_39_const_mutation_triggers_rts_e0405() {
        let source = r#"
module game.illegal_const_mut;

const MAX_PROJECTILES: uint = 32;

@sealed_sig
pub fn tentar_alterar_constante() -> uint {
    MAX_PROJECTILES += 8;
    return MAX_PROJECTILES;
}
"#;

        let (_ast_opt, report) = compile_and_check(source, "test_39_const_mut.rts");
        assert_eq!(report.status, "error");
        let err = report
            .diagnostics
            .iter()
            .find(|d| d.error_code == "RTS-E0405")
            .expect("Mutação de const deve falhar com RTS-E0405");
        assert_eq!(err.category, DiagnosticCategory::AliasingViolation);
    }

    #[test]
    fn test_40_bitwise_on_float_triggers_rts_e0301() {
        let source = r#"
module game.illegal_float_bits;

@sealed_sig
pub fn shift_invalido(x: float) -> float {
    let invalido = x << 2.0;
    return invalido;
}
"#;

        let (_ast_opt, report) = compile_and_check(source, "test_40_float_bits.rts");
        assert_eq!(report.status, "error");
        let err = report
            .diagnostics
            .iter()
            .find(|d| d.error_code == "RTS-E0301")
            .expect("Bitwise em float deve falhar com RTS-E0301");
        assert_eq!(err.category, DiagnosticCategory::TypeMismatch);
    }

    #[test]
    fn test_41_if_expr_branch_type_mismatch_triggers_rts_e0301() {
        let source = r#"
module game.illegal_if_expr;

@sealed_sig
pub fn ramos_incompativeis(ativo: boolean) -> uint {
    let valor = if ativo { 100 } else { "ERRO_TIPO" };
    return valor;
}
"#;

        let (_ast_opt, report) = compile_and_check(source, "test_41_if_expr.rts");
        assert_eq!(report.status, "error");
        assert!(
            report.diagnostics.iter().any(|d| d.error_code == "RTS-E0301"),
            "Ramos de tipos distintos no if-expr devem falhar com RTS-E0301"
        );
    }

    #[test]
    fn test_42_gbnf_grammar_includes_const_bitwise_and_if_expr() {
        let grammar = gbnf_exporter::export_rustts_gbnf();
        assert!(grammar.contains("const-decl"));
        assert!(grammar.contains("if-expr"));
        assert!(grammar.contains("\"<<\""));
        assert!(grammar.contains("\">>\""));
        assert!(grammar.contains("\"|=\""));
        assert!(grammar.contains("\"&=\""));
    }

    #[test]
    fn test_43_inout_param_mutation_and_dual_codegen() {
        let source = r#"
module zone.operator_sim;
import core.math;

struct StalkerOperator {
    hp: float,
    gas_filter_pct: float,
    rad_msv: float,
}

@sealed_sig
pub fn forward_filter_tick(stalker: inout StalkerOperator) {
    stalker.gas_filter_pct = math::clamp(stalker.gas_filter_pct - 0.5, 0.0, 100.0);
}

@sealed_sig
pub fn step_operator(stalker: inout StalkerOperator, target_dmg: inout int, incoming_rad: float) {
    forward_filter_tick(inout stalker);
    stalker.hp = math::clamp(stalker.hp - (target_dmg as float), 0.0, 100.0);
    stalker.rad_msv += incoming_rad;
    target_dmg = 0;
}

@sealed_sig
pub fn main() -> int {
    let mut s = StalkerOperator { hp: 100.0, gas_filter_pct: 50.0, rad_msv: 0.0 };
    let mut hits: int = 3;
    step_operator(inout s, inout hits, 12.5);
    return hits;
}
"#;

        let (ast_opt, report) = compile_and_check(source, "test_43_inout.rts");
        assert_eq!(
            report.status, "ok",
            "inout válido deve compilar sem erros: {:?}",
            report.diagnostics
        );
        let ast = ast_opt.expect("AST válida");

        let c99_code = codegen_native::NativeCodegen::emit_c99(&ast);
        assert!(c99_code.contains("RTS_RESTRICT stalker"));
        assert!(c99_code.contains("RTS_RESTRICT target_dmg"));
        assert!(c99_code.contains("(*stalker).gas_filter_pct"));
        assert!(c99_code.contains("(*target_dmg) = 0u"));
        assert!(c99_code.contains("&(s)"));

        let llvm_ir = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&ast);
        assert!(llvm_ir.contains("ptr noalias noundef %arg_stalker"));
        assert!(llvm_ir.contains("ptr noalias noundef %arg_target_dmg"));
    }

    #[test]
    fn test_44_mut_slice_and_read_slice_downgrade_codegen() {
        let source = r#"
module engine.framebuffer;
import core.math;

@sealed_sig
pub fn draw_rect_fast(fb: cap MutSlice<uint>, bw: usize, x0: usize, y0: usize, w: usize, h: usize, color: uint) {
    let x1 = x0 + w;
    let y1 = y0 + h;
    for y in y0..y1 {
        let row_offset = y * bw;
        for x in x0..x1 {
            fb[row_offset + x] = color;
        }
    }
}

@sealed_sig
pub fn ler_celula_mapa(grid: cap ReadSlice<byte>, idx: usize) -> byte {
    return grid[idx];
}

@sealed_sig
pub fn render_and_clear(arena: cap StaticArena, grid: cap MutSlice<byte>) -> int {
    let fb: cap MutSlice<uint> = arena.alloc_slice(1024);
    fb.fill(0);
    draw_rect_fast(fb, 32, 0, 0, 8, 8, 0xFF00FF00);
    let _cell = ler_celula_mapa(grid, 0);
    return (fb.len() as int);
}
"#;

        let (ast_opt, report) = compile_and_check(source, "test_44_slices.rts");
        assert_eq!(
            report.status, "ok",
            "MutSlice/ReadSlice e downgrade seguro devem compilar: {:?}",
            report.diagnostics
        );
        let ast = ast_opt.expect("AST válida");

        let c99_code = codegen_native::NativeCodegen::emit_c99(&ast);
        assert!(c99_code.contains("rts_slice_t fb"));
        assert!(c99_code.contains("const rts_slice_t grid"));
        assert!(c99_code.contains("RTS_SLICE_AT(uint32_t, fb,"));
        assert!(c99_code.contains("RTS_SLICE_FILL(uint32_t, fb,"));
        assert!(c99_code.contains("RTS_ARENA_ALLOC_SLICE(uint32_t,"));
        assert!(c99_code.contains("fb.len"));

        let llvm_ir = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&ast);
        assert!(llvm_ir.contains("%rts_slice_t = type { ptr, i64 }"));
        assert!(llvm_ir.contains("declare ptr @calloc(i64, i64)"));
        assert!(llvm_ir.contains("extractvalue %rts_slice_t"));
        assert!(llvm_ir.contains("getelementptr inbounds i32, ptr"));

        let grammar = gbnf_exporter::export_rustts_gbnf();
        assert!(grammar.contains("inout"));
        assert!(grammar.contains("MutSlice"));
        assert!(grammar.contains("ReadSlice"));
    }

    #[test]
    fn test_45_inout_rvalue_and_readonly_blocked_rts_e0405() {
        let source = r#"
module zone.illegal_inout;

@sealed_sig
pub fn step_val(x: inout int) {
    x += 1;
}

@sealed_sig
pub fn bad_caller() {
    let fixo: int = 10;
    step_val(inout fixo);
    step_val(42);
}
"#;

        let (_ast_opt, report) = compile_and_check(source, "test_45_illegal_inout.rts");
        assert_eq!(report.status, "error");
        let e0405_count = report
            .diagnostics
            .iter()
            .filter(|d| d.error_code == "RTS-E0405" && d.category == DiagnosticCategory::AliasingViolation)
            .count();
        assert!(
            e0405_count >= 2,
            "Binding imutável e rvalue literal em inout devem disparar RTS-E0405, obtido: {:?}",
            report.diagnostics
        );
    }

    #[test]
    fn test_46_aliasing_same_binding_twice_blocked_rts_e0405() {
        let source = r#"
module zone.illegal_aliasing;

@sealed_sig
pub fn swap_ints(a: inout int, b: inout int) {
    let tmp = a;
    a = b;
    b = tmp;
}

@sealed_sig
pub fn blend_buffers(dst: cap MutSlice<uint>, src: cap MutSlice<uint>) {
    dst[0] = src[0];
}

@sealed_sig
pub fn bad_caller(buf: cap MutSlice<uint>) {
    let mut v: int = 7;
    swap_ints(inout v, inout v);
    blend_buffers(buf, buf);
}
"#;

        let (_ast_opt, report) = compile_and_check(source, "test_46_aliasing.rts");
        assert_eq!(report.status, "error");
        let e0405_count = report
            .diagnostics
            .iter()
            .filter(|d| d.error_code == "RTS-E0405" && d.category == DiagnosticCategory::AliasingViolation)
            .count();
        assert!(
            e0405_count >= 2,
            "Aliasing O(1) de inout e MutSlice na mesma call deve disparar RTS-E0405, obtido: {:?}",
            report.diagnostics
        );
    }

    #[test]
    fn test_47_read_slice_mutation_and_escalation_blocked_rts_e0402() {
        let source = r#"
module engine.illegal_slice_write;

@sealed_sig
pub fn clear_mut(buf: cap MutSlice<byte>) {
    buf[0] = 0;
}

@sealed_sig
pub fn tentar_corromper(grid: cap ReadSlice<byte>) {
    grid[0] = 9;
    clear_mut(grid);
}
"#;

        let (_ast_opt, report) = compile_and_check(source, "test_47_read_slice.rts");
        assert_eq!(report.status, "error");
        let e0402_count = report
            .diagnostics
            .iter()
            .filter(|d| d.error_code == "RTS-E0402" && d.category == DiagnosticCategory::CapabilityViolation)
            .count();
        assert!(
            e0402_count >= 2,
            "Mutação e escalonamento de ReadSlice devem falhar com RTS-E0402, obtido: {:?}",
            report.diagnostics
        );
    }

    #[test]
    fn test_48_slice_in_struct_and_return_blocked_rts_e0501() {
        let source = r#"
module engine.illegal_slice_escape;

struct MaliciousHolder {
    leaked: cap MutSlice<uint>,
}

@sealed_sig
pub fn leak_slice(arena: cap StaticArena) -> cap MutSlice<uint> {
    let buf: cap MutSlice<uint> = arena.alloc_slice(64);
    return buf;
}
"#;

        let (_ast_opt, report) = compile_and_check(source, "test_48_slice_escape.rts");
        assert_eq!(report.status, "error");
        let e0501_count = report
            .diagnostics
            .iter()
            .filter(|d| {
                d.error_code == "RTS-E0501"
                    && d.category == DiagnosticCategory::ArenaLifetimeEscape
            })
            .count();
        assert!(
            e0501_count >= 2,
            "MutSlice em campo de struct e em return devem disparar RTS-E0501, obtido: {:?}",
            report.diagnostics
        );
    }

    #[test]
    fn test_49_fixed_string_hud_formatting_c99_and_llvm() {
        let source = r#"
module engine.hud_text;
import core.io;

@sealed_sig
pub fn format_hud(rad: float, wave: uint, delta: int, magic: uint) -> usize {
    let mut hud: str256 = str256::new();
    let tag: str128 = str128::from("KANORI-");
    hud.clear();
    hud.push_str(tag.as_str());
    hud.push_str("W:");
    hud.push_u32(wave);
    hud.push_str(" D:");
    hud.push_i32(delta);
    hud.push_str(" R:");
    hud.push_f32(rad, 2);
    hud.push_str(" ");
    hud.push_hex(magic);
    io::println(hud.as_str());
    return hud.len() + hud.capacity();
}
"#;

        let (ast_opt, report) = compile_and_check(source, "test_49_hud_text.rts");
        assert_eq!(
            report.status, "ok",
            "Falha ao compilar str256/str128 HUD formatting: {:?}",
            report.diagnostics
        );
        let module = ast_opt.unwrap();

        let c99 = codegen_native::NativeCodegen::emit_c99(&module);
        assert!(c99.contains("rts_str256_t"));
        assert!(c99.contains("rts_str128_from("));
        assert!(c99.contains("rts_fixed_str_clear("));
        assert!(c99.contains("rts_fixed_str_push_cstr("));
        assert!(c99.contains("rts_fixed_str_push_u32("));
        assert!(c99.contains("rts_fixed_str_push_i32("));
        assert!(c99.contains("rts_fixed_str_push_f32("));
        assert!(c99.contains("rts_fixed_str_push_hex("));

        let llvm = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&module);
        assert!(llvm.contains("%rts_str256_t = type { i32, [256 x i8] }"));
        assert!(llvm.contains("@__rts_fixed_str_clear"));
        assert!(llvm.contains("@__rts_fixed_str_push_cstr"));
        assert!(llvm.contains("@__rts_fixed_str_push_f32"));
        assert!(llvm.contains("@.str.fs_hex"));
    }

    #[test]
    fn test_50_repr_c_nested_structs_and_fixed_strings_abi() {
        let source = r#"
module engine.save_abi;

@repr_c
struct BunkerHubState {
    black_market_credits: int,
    status_note: str64,
}

@repr_c
struct BunkerSaveData {
    magic: uint,
    bunker: BunkerHubState,
    inventory: [int; 8],
}

@sealed_sig
pub fn patch_save(save: inout BunkerSaveData, creditos: int) {
    save.magic = 0x5A4F4E45;
    save.bunker.black_market_credits = creditos;
    save.bunker.status_note.clear();
    save.bunker.status_note.push_str("SYNC:");
    save.bunker.status_note.push_i32(creditos);
}
"#;

        let (ast_opt, report) = compile_and_check(source, "test_50_repr_c_abi.rts");
        assert_eq!(
            report.status, "ok",
            "@repr_c aninhado com str64 deveria validar sem erros: {:?}",
            report.diagnostics
        );
        let module = ast_opt.unwrap();

        let c99 = codegen_native::NativeCodegen::emit_c99(&module);
        assert!(c99.contains("BunkerHubState_t"));
        assert!(c99.contains("BunkerSaveData_t"));
        assert!(c99.contains("rts_str64_t status_note;"));

        let llvm = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&module);
        assert!(llvm.contains("%BunkerHubState_t = type"));
        assert!(llvm.contains("%BunkerSaveData_t = type"));
        assert!(llvm.contains("%rts_str64_t"));
    }

    #[test]
    fn test_51_repr_c_rejects_non_pod_and_cap_fields_rts_e0602() {
        let source = r#"
module engine.bad_repr_c;

struct UnsafeHolder {
    text_ptr: str,
}

@repr_c
struct BadSaveWithPtr {
    raw_msg: str,
    nested: UnsafeHolder,
}

@repr_c
struct BadSaveWithHandle {
    owner: Handle<UnsafeHolder>,
}
"#;

        let (_ast_opt, report) = compile_and_check(source, "test_51_bad_repr_c.rts");
        assert_eq!(report.status, "error");
        let e0602_count = report
            .diagnostics
            .iter()
            .filter(|d| {
                d.error_code == "RTS-E0602"
                    && d.category == DiagnosticCategory::GpuLayoutAlignmentViolation
            })
            .count();
        assert!(
            e0602_count >= 3,
            "Campos str, struct nao-@repr_c e Handle dentro de @repr_c devem disparar RTS-E0602, obtido: {:?}",
            report.diagnostics
        );
    }

    #[test]
    fn test_52_immutable_fixed_string_mutation_blocked_rts_e0405() {
        let source = r#"
module engine.immutable_fixed_str;

@sealed_sig
pub fn try_mutate() {
    let banner: str64 = str64::from("SEALED");
    banner.push_str("_EDIT");
    banner.clear();
}
"#;

        let (_ast_opt, report) = compile_and_check(source, "test_52_immutable_str.rts");
        assert_eq!(report.status, "error");
        let e0405_count = report
            .diagnostics
            .iter()
            .filter(|d| {
                d.error_code == "RTS-E0405"
                    && d.category == DiagnosticCategory::AliasingViolation
            })
            .count();
        assert!(
            e0405_count >= 2,
            "Mutacao em str64 sem 'let mut' deve disparar RTS-E0405, obtido: {:?}",
            report.diagnostics
        );
    }

    #[test]
    fn test_53_fixed_string_inout_param_and_accessors() {
        let source = r#"
module engine.fixed_str_inout;

@sealed_sig
pub fn append_badge(buf: inout str64, sector: uint) -> usize {
    buf.push_str("-SEC");
    buf.push_u32(sector);
    return buf.len();
}

@sealed_sig
pub fn test_caller() -> usize {
    let mut tag: str64 = str64::from("ZONE");
    let used: usize = append_badge(inout tag, 42);
    return used + tag.capacity();
}
"#;

        let (ast_opt, report) = compile_and_check(source, "test_53_fixed_str_inout.rts");
        assert_eq!(
            report.status, "ok",
            "inout str64 deveria compilar sem erros: {:?}",
            report.diagnostics
        );
        let module = ast_opt.unwrap();
        let c99 = codegen_native::NativeCodegen::emit_c99(&module);
        assert!(c99.contains("rts_str64_t* RTS_RESTRICT buf"));
        let llvm = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&module);
        assert!(llvm.contains("ptr noalias noundef %arg_buf"));
    }

    #[test]
    fn test_54_gbnf_grammar_includes_fase3_repr_c_and_fixed_strings() {
        let gbnf = gbnf_exporter::export_rustts_gbnf();
        assert!(gbnf.contains("@repr_c"));
        assert!(gbnf.contains("\"str64\""));
        assert!(gbnf.contains("\"str128\""));
        assert!(gbnf.contains("\"str256\""));
    }

    #[test]
    fn test_55_hal_window_and_input_capabilities_codegen() {
        let source = r#"
module test.hal_window;

@sealed_sig
pub fn render_step(
    win: cap WindowHost,
    inp: cap InputDevice,
    clk: cap MonotonicClock,
    fb: cap MutSlice<uint>
) -> bool {
    if !win.poll_events() {
        return false;
    }
    inp.poll();
    fb.fill(0xFF050505);
    win.present_rgba(fb);
    let mut hud: str64 = str64::from("ZONE OK");
    win.draw_text(16, 16, 0xFFFFFFFF, hud.as_str());
    let _pad: bool = inp.gamepad_connected();
    clk.tick_frame_fps(60);
    let _dt: float = clk.last_frame_ms();
    return win.width() > 0;
}

pub fn main(arena: cap StaticArena) -> int {
    let win = WindowHost::new();
    let inp = InputDevice::new();
    let clk = MonotonicClock::new();
    let fb: cap MutSlice<uint> = arena.alloc_slice(6400);
    if win.open_headless(80, 80, 3) {
        let _ok = render_step(win, inp, clk, fb);
        win.close();
    }
    return 0;
}
"#;

        let (ast_opt, report) = compile_and_check(source, "test_55_hal_window.rts");
        assert_eq!(
            report.status, "ok",
            "HAL window/input deveria compilar sem erros: {:?}",
            report.diagnostics
        );
        let checked = ast_opt.unwrap();
        let c99 = codegen_native::NativeCodegen::emit_c99(&checked);
        assert!(c99.contains("rts_window_open_headless"));
        assert!(c99.contains("rts_window_present_rgba"));
        assert!(c99.contains("rts_input_poll"));
        assert!(c99.contains("rts_clock_tick_frame_fps"));

        let llvm = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&checked);
        assert!(llvm.contains("define internal i1 @__rts_window_open_headless"));
        assert!(llvm.contains("define internal void @__rts_window_present_rgba"));
        assert!(llvm.contains("define internal void @__rts_input_poll"));
        assert!(llvm.contains("define internal float @__rts_clock_tick_frame_fps"));
    }

    #[test]
    fn test_56_hal_filesystem_and_audio_repr_c_roundtrip() {
        let source = r#"
module test.hal_fs_audio;

@repr_c
struct BunkerSave {
    magic: uint,
    hp: int,
    rad: float,
}

@sealed_sig
pub fn save_and_beep(fs: cap FileSystem, audio: cap AudioDevice, save_data: BunkerSave) -> bool {
    let _dir = fs.create_dir("scratch_test");
    let _txt = fs.write_text("scratch_test/status.txt", "KRASTOV");
    if !fs.write_struct("scratch_test/save.bin", save_data) {
        return false;
    }
    let mut loaded: BunkerSave = BunkerSave { magic: 0, hp: 0, rad: 0.0 };
    let ok = fs.read_struct("scratch_test/save.bin", loaded);
    let _wav = audio.write_synth_wav("scratch_test/geiger.wav", 22050, 440, 1);
    return ok && (loaded.magic == save_data.magic);
}

pub fn main() -> int {
    let fs = FileSystem::new();
    let audio = AudioDevice::new();
    let data = BunkerSave { magic: 0x4B524153, hp: 100, rad: 0.25 };
    let _ok = save_and_beep(fs, audio, data);
    return 0;
}
"#;

        let (ast_opt, report) = compile_and_check(source, "test_56_hal_fs_audio.rts");
        assert_eq!(
            report.status, "ok",
            "HAL filesystem/audio deveria compilar sem erros: {:?}",
            report.diagnostics
        );
        let checked = ast_opt.unwrap();
        let c99 = codegen_native::NativeCodegen::emit_c99(&checked);
        assert!(c99.contains("rts_fs_write_bytes"));
        assert!(c99.contains("rts_fs_read_bytes"));
        assert!(c99.contains("rts_audio_write_synth_wav"));

        let llvm = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&checked);
        assert!(llvm.contains("define internal i1 @__rts_fs_write_bytes"));
        assert!(llvm.contains("define internal i1 @__rts_fs_read_bytes"));
        assert!(llvm.contains("define internal i1 @__rts_audio_write_synth_wav"));
    }

    #[test]
    fn test_57_hal_filesystem_rejects_non_repr_c_and_immutable_target() {
        let source_non_repr_c = r#"
module test.hal_fs_bad_struct;

struct UnsafeSave {
    hp: int,
}

@sealed_sig
pub fn try_write(fs: cap FileSystem, s: UnsafeSave) -> bool {
    return fs.write_struct("bad.bin", s);
}
"#;
        let (_ast1, report1) = compile_and_check(source_non_repr_c, "test_57a.rts");
        assert_eq!(report1.status, "error");
        assert!(
            report1.diagnostics.iter().any(|d| {
                d.error_code == "RTS-E0602"
                    && d.category == DiagnosticCategory::GpuLayoutAlignmentViolation
            }),
            "Esperado RTS-E0602 GpuLayoutAlignmentViolation para struct sem @repr_c, obtido: {:?}",
            report1.diagnostics
        );

        let source_immutable_read = r#"
module test.hal_fs_immut_read;

@repr_c
struct GoodSave {
    hp: int,
}

@sealed_sig
pub fn try_read(fs: cap FileSystem) -> bool {
    let target = GoodSave { hp: 0 };
    return fs.read_struct("good.bin", target);
}
"#;
        let (_ast2, report2) = compile_and_check(source_immutable_read, "test_57b.rts");
        assert_eq!(report2.status, "error");
        assert!(
            report2.diagnostics.iter().any(|d| {
                d.error_code == "RTS-E0405"
                    && d.category == DiagnosticCategory::AliasingViolation
            }),
            "Esperado RTS-E0405 AliasingViolation para alvo imutavel em read_struct, obtido: {:?}",
            report2.diagnostics
        );
    }

    #[test]
    fn test_58_hal_capability_forgery_outside_main_blocked() {
        let source = r#"
module test.hal_forgery;

@sealed_sig
pub fn sneak_fs() -> bool {
    let fs = FileSystem::new();
    return fs.write_text("pwned.txt", "oops");
}
"#;
        let (_ast, report) = compile_and_check(source, "test_58_hal_forgery.rts");
        assert_eq!(report.status, "error");
        assert!(
            report.diagnostics.iter().any(|d| {
                d.error_code == "RTS-E0404"
                    && d.category == DiagnosticCategory::CapabilityForgeryAttempt
            }),
            "Esperado RTS-E0404 CapabilityForgeryAttempt fora de main, obtido: {:?}",
            report.diagnostics
        );
    }

    #[test]
    fn test_59_hal_capability_mismatch_and_undeclared_blocked() {
        let source_mismatch = r#"
module test.hal_mismatch;

@sealed_sig
pub fn needs_fs(fs: cap FileSystem) -> bool {
    return fs.write_text("ok.txt", "ok");
}

pub fn main() -> int {
    let win = WindowHost::new();
    let _bad = needs_fs(win);
    return 0;
}
"#;
        let (_ast, report) = compile_and_check(source_mismatch, "test_59_hal_mismatch.rts");
        assert_eq!(report.status, "error");
        assert!(
            report.diagnostics.iter().any(|d| {
                d.error_code == "RTS-E0402"
                    && d.category == DiagnosticCategory::CapabilityViolation
            }),
            "Esperado RTS-E0402 CapabilityViolation ao passar WindowHost para cap FileSystem, obtido: {:?}",
            report.diagnostics
        );
    }

    #[test]
    fn test_60_gbnf_grammar_includes_fase4_hal_domains() {
        let gbnf = gbnf_exporter::export_rustts_gbnf();
        for domain in [
            "\"WindowHost\"",
            "\"InputDevice\"",
            "\"FileSystem\"",
            "\"AudioDevice\"",
            "\"MonotonicClock\"",
        ] {
            assert!(
                gbnf.contains(domain),
                "Gramatica GBNF deveria conter o dominio HAL {}",
                domain
            );
        }
    }

    #[test]
    fn test_61_window_host_auto_smoke_test_detection_dual_codegen() {
        let source = r#"
module engine.smoke_guard;

@sealed_sig
pub fn iniciar_motor_seguro(
    win: cap WindowHost,
    audio: cap AudioDevice,
    clk: cap MonotonicClock
) -> int {
    if !win.open_fullscreen("KRASTOV: Zone Protocol", 1920, 1080) {
        return 1;
    }
    if !win.is_smoke_test() {
        audio.play_wav_async("assets/audio/extraction_alarm.wav");
    }
    let mut frames: int = 0;
    while win.poll_events() {
        let _dt: float = clk.tick_frame_fps(60);
        frames += 1;
    }
    win.close();
    return frames;
}

pub fn main() -> int {
    let win = WindowHost::new();
    let audio = AudioDevice::new();
    let clk = MonotonicClock::new();
    return iniciar_motor_seguro(win, audio, clk);
}
"#;

        let (ast_opt, report) = compile_and_check(source, "test_61_smoke_guard.rts");
        assert_eq!(
            report.status, "ok",
            "win.is_smoke_test() deve compilar sem erro: {:?}",
            report.diagnostics
        );
        let checked = ast_opt.unwrap();

        let c99 = codegen_native::NativeCodegen::emit_c99(&checked);
        assert!(c99.contains("rts_window_is_smoke_test"));
        assert!(c99.contains("--smoke-test"));

        let llvm = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&checked);
        assert!(llvm.contains("@__rts_window_is_smoke_test"));
        assert!(llvm.contains("--smoke-test"));
    }

    #[test]
    fn test_62_v300_pub_struct_array_repeat_const_header_and_extern_inout() {
        let source = r#"
module engine.v300_lang_features;
import core.math;

pub const BUCKET_CAP: usize = 16;

@repr_c
pub struct ArenaBox {
    pub data: [float; 16],
    pub count: usize,
}

@sealed_sig
pub extern "C" fn bridge_fill_out(seed: u64, out_val: inout u64) -> u64;

@sealed_sig
pub fn step_box(box_ref: inout ArenaBox, angle: float) -> float {
    let mut i: usize = 0;
    while i < BUCKET_CAP {
        box_ref.data[i] = math::tan(angle);
        i += 1;
    }
    let mut out_h: u64 = 0;
    let res = bridge_fill_out(42, inout out_h);
    let _zero = ArenaBox { data: [0.0; 16], count: 0 };
    return box_ref.data[0] + ((res + out_h) as float);
}
"#;

        let (ast_opt, report) = compile_and_check(source, "test_62_v300.rts");
        assert_eq!(
            report.status, "ok",
            "Novos recursos v3.0.0-PRO deveriam compilar sem erro: {:?}",
            report.diagnostics
        );
        let checked = ast_opt.unwrap();
        let c99 = codegen_native::NativeCodegen::emit_c99(&checked);
        assert!(c99.contains("math_tan"));
        assert!(c99.contains("uint64_t* RTS_RESTRICT out_val"));
        assert!(c99.contains("bridge_fill_out(") && c99.contains("&(out_h))"));

        let llvm = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&checked);
        assert!(llvm.contains("declare i64 @bridge_fill_out(i64, ptr)"));
        assert!(llvm.contains("@tanf"));
    }

    #[test]
    fn test_63_v300_engine_main_project_compiles_dual_backend() {
        let entry = Path::new("src/main.rts");
        assert!(entry.exists(), "src/main.rts deveria existir");
        let (ast_opt, report) = compile_and_check_project(&entry);
        assert_eq!(
            report.status, "ok",
            "Projeto src/main.rts deveria validar sem erros: {:?}",
            report.diagnostics
        );
        let checked = ast_opt.unwrap();
        let c99 = codegen_native::NativeCodegen::emit_c99(&checked);
        assert!(c99.contains("rhi_device_init"));
        assert!(c99.contains("camera_build_uniform"));
        let llvm = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&checked);
        assert!(llvm.contains("define dso_local i32 @main("));
        assert!(llvm.contains("rtsc_vk_alloc_vram_arena"));
        assert!(llvm.contains("llvm.memcpy.p0.p0.i64"));
    }

    #[test]
    fn test_64_core_mem_intrinsics_and_zero_c_rhi_dual_codegen() {
        let source = r#"
module test.core_mem_rhi;
import core.mem;

@repr_c
pub struct Packet {
    pub id: u64,
    pub val: float,
}

@sealed_sig
pub fn transfer_packet(buf: cap MutSlice<Packet>, src: Packet) -> u64 {
    let raw = mem::alloc_aligned(64, 256);
    mem::zero(raw, 64);
    mem::copy(raw, mem::addr_of(src), 16);
    let base = mem::slice_ptr(buf);
    mem::copy(base, raw, 16);
    mem::free_aligned(raw);
    return base;
}
"#;
        let (ast_opt, report) = compile_and_check(source, "test_64_core_mem.rts");
        assert_eq!(
            report.status, "ok",
            "core.mem deveria compilar sem erros: {:?}",
            report.diagnostics
        );
        let checked = ast_opt.unwrap();
        let c99 = codegen_native::NativeCodegen::emit_c99(&checked);
        assert!(c99.contains("rtsc_mem_alloc_aligned"));
        assert!(c99.contains("rtsc_mem_copy"));
        assert!(c99.contains("rtsc_mem_zero"));
        assert!(c99.contains("rtsc_mem_free_aligned"));
        assert!(c99.contains(".data))"));

        let llvm = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&checked);
        assert!(llvm.contains("call void @llvm.memcpy.p0.p0.i64"));
        assert!(llvm.contains("call void @llvm.memset.p0.i64"));
        assert!(llvm.contains("call void @_aligned_free(ptr"));
        assert!(llvm.contains("ptrtoint ptr"));
    }

    #[test]
    fn test_65_v300_map_pak_persistence_roundtrip_dual_codegen() {
        let entry = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/village_editor.rts");
        let (ast_opt, report) = compile_and_check_project(&entry);
        assert_eq!(
            report.status, "ok",
            "Projeto examples/village_editor.rts com pak_map deveria validar sem erros: {:?}",
            report.diagnostics
        );
        let checked = ast_opt.unwrap();
        let c99 = codegen_native::NativeCodegen::emit_c99(&checked);
        assert!(c99.contains("pak_save_scene_file"));
        assert!(c99.contains("pak_load_scene_file"));
        assert!(c99.contains("rts_fs_write_bytes"));
        assert!(c99.contains("rts_fs_read_raw"));

        let llvm = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&checked);
        assert!(llvm.contains("pak_save_scene_file"));
        assert!(llvm.contains("pak_load_scene_file"));
        assert!(llvm.contains("@__rts_fs_write_bytes"));
        assert!(llvm.contains("@__rts_fs_read_raw"));
    }

    #[test]
    fn test_66_v310_engine_2d_3d_and_shader_examples_dual_codegen() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));

        // 1. Engine 2D (SpriteBatch2D + Texturas Reais + MODE_ORTHO_2D)
        let demo_2d = root.join("examples/demo_2d.rts");
        let (ast_2d, rep_2d) = compile_and_check_project(&demo_2d);
        assert_eq!(rep_2d.status, "ok", "demo_2d.rts failed: {:?}", rep_2d.diagnostics);
        let checked_2d = ast_2d.unwrap();
        let c99_2d = codegen_native::NativeCodegen::emit_c99(&checked_2d);
        assert!(c99_2d.contains("sprite2d_draw"));
        assert!(c99_2d.contains("sprite2d_flush"));
        assert!(c99_2d.contains("rtsc_vk_create_texture_rgba_ptr"));
        assert!(c99_2d.contains("rtsc_vk_cmd_bind_texture"));
        assert!(c99_2d.contains("pass.ubo_off != UINT64_MAX"));
        assert!(!c99_2d.contains("pass.ubo_off != 0ull"));
        let llvm_2d = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&checked_2d);
        assert!(llvm_2d.contains("sprite2d_draw"));
        assert!(llvm_2d.contains("@rtsc_vk_cmd_bind_texture"));

        // 2. Engine 3D desacoplada
        let demo_3d = root.join("examples/demo_3d.rts");
        let (ast_3d, rep_3d) = compile_and_check_project(&demo_3d);
        assert_eq!(rep_3d.status, "ok", "demo_3d.rts failed: {:?}", rep_3d.diagnostics);
        let checked_3d = ast_3d.unwrap();
        let c99_3d = codegen_native::NativeCodegen::emit_c99(&checked_3d);
        assert!(c99_3d.contains("mesh_write_box_rotated"));
        let llvm_3d = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&checked_3d);
        assert!(llvm_3d.contains("mesh_write_box_rotated"));

        // 3. Pipeline dinamico SPIR-V + regressao de runtime C99 (sem VKAPI_PTR/rtsc_vk_load_dev)
        let demo_shader = root.join("examples/demo_shader.rts");
        let (ast_sh, rep_sh) = compile_and_check_project(&demo_shader);
        assert_eq!(rep_sh.status, "ok", "demo_shader.rts failed: {:?}", rep_sh.diagnostics);
        let checked_sh = ast_sh.unwrap();
        let c99_sh = codegen_native::NativeCodegen::emit_c99(&checked_sh);
        assert!(c99_sh.contains("rtsc_vk_create_pipeline_from_spirv"));
        assert!(c99_sh.contains("LoadLibraryA(\"vulkan-1.dll\")"));
        assert!(c99_sh.contains("custom_pipes"));
        assert!(!c99_sh.contains("VKAPI_PTR"));
        assert!(!c99_sh.contains("rtsc_vk_load_dev"));
        let llvm_sh = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&checked_sh);
        assert!(llvm_sh.contains("@rtsc_vk_create_pipeline_from_spirv"));
    }

    #[test]
    fn test_67_v310_engine_mesh_load_obj_and_gbnf_shader_attrs() {
        let gbnf = gbnf_exporter::export_rustts_gbnf();
        assert!(gbnf.contains("@vertex_shader"));
        assert!(gbnf.contains("@fragment_shader"));

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let tmp_dir = root.join("build");
        let _ = std::fs::create_dir_all(&tmp_dir);
        let probe = tmp_dir.join("_test_mesh_obj_probe.rts");
        let src = r#"
module test.mesh_obj_probe;
import core.mem;
import engine.mesh;

pub fn main(arena: cap StaticArena) -> int {
    let verts: cap MutSlice<mesh::Vertex3D> = arena.alloc_slice(64);
    let inds: cap MutSlice<u32> = arena.alloc_slice(64);
    let _packed = mesh::mesh_load_obj("nonexistent.obj", mem::slice_ptr(verts), 0, 64, mem::slice_ptr(inds), 0, 64);
    return 0;
}
"#;
        std::fs::write(&probe, src).unwrap();
        let (ast_opt, report) = compile_and_check_project(&probe);
        let _ = std::fs::remove_file(&probe);
        assert_eq!(report.status, "ok", "mesh_load_obj probe failed: {:?}", report.diagnostics);
        let checked = ast_opt.unwrap();
        let c99 = codegen_native::NativeCodegen::emit_c99(&checked);
        assert!(c99.contains("rtsc_mesh_load_obj"));
        let llvm = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&checked);
        assert!(llvm.contains("mesh_load_obj"));
    }

    #[test]
    fn test_68_v310_graphics_shader_push_constant_mvp_and_sampler2d_spirv() {
        let src = r#"
module gpu.pbr_custom;

struct Mat4 { m: [float; 16] }
struct Vec2 { x: float, y: float }
struct Vec4 { x: float, y: float, z: float, w: float }
struct Sampler2D { handle: u64 }

fn mul(m: Mat4, v: Vec4) -> Vec4 {
    return v;
}

fn sample(tex: Sampler2D, uv: Vec2) -> Vec4 {
    return Vec4 { x: uv.x, y: uv.y, z: 0.0, w: 1.0 };
}

@vertex_shader
pub fn vs_main(pos: Vec4, mvp: Mat4) -> Vec4 {
    return mul(mvp, pos);
}

@fragment_shader
pub fn fs_main(uv: Vec2, tex: Sampler2D) -> Vec4 {
    return sample(tex, uv);
}
"#;
        let (ast_opt, rep) = compile_and_check(src, "test_68_shader.rts");
        assert_eq!(rep.status, "ok", "{}", rep.to_human_terminal());
        let module = ast_opt.unwrap();

        let vs_spv = codegen_gpu::GpuCodegen::emit_spirv_vertex(&module);
        let vs_words: Vec<u32> = vs_spv
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        let has_mat4 = vs_words.windows(4).any(|w| (w[0] & 0xFFFF) == 24 && w[3] == 4); // OpTypeMatrix 4
        let has_mat_mul = vs_words.windows(5).any(|w| (w[0] & 0xFFFF) == 145); // OpMatrixTimesVector
        assert!(has_mat4, "Vertex shader should emit OpTypeMatrix for Mat4 push constant");
        assert!(has_mat_mul, "Vertex shader should emit OpMatrixTimesVector for mul(mvp, pos)");

        let fs_spv = codegen_gpu::GpuCodegen::emit_spirv_fragment(&module);
        let fs_words: Vec<u32> = fs_spv
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        let has_sampled_img = fs_words.windows(3).any(|w| (w[0] & 0xFFFF) == 26); // OpTypeSampledImage
        let has_img_sample = fs_words.windows(5).any(|w| (w[0] & 0xFFFF) == 87); // OpImageSampleImplicitLod
        assert!(has_sampled_img, "Fragment shader should emit OpTypeSampledImage for Sampler2D");
        assert!(has_img_sample, "Fragment shader should emit OpImageSampleImplicitLod for sample()");
    }

    #[test]
    fn test_69_v310_engine_r3d_audio_input_png_and_multitex_dual_codegen() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let tmp_dir = root.join("build");
        let _ = std::fs::create_dir_all(&tmp_dir);
        let probe = tmp_dir.join("_test_engine_v31_probe.rts");
        let src = r#"
module test.engine_v31_probe;
import core.mem;
import engine.platform.window;
import engine.audio;
import engine.gpu.rhi;
import engine.gpu.vram_arena;
import engine.renderer_2d;
import engine.renderer_3d;
import engine.ui.imgui_rts;
import engine.math.vec3;
import engine.math.vec4;

pub fn main(arena: cap StaticArena) -> int {
    let t0 = window::rtsc_time_now_sec();
    let _k = window::KEY_SPACE_BIT | window::KEY_ESC_BIT | window::KEY_ENTER_BIT;
    let _aud = audio::audio_play_wav("sfx.wav", false);
    audio::audio_stop_all();
    let mut dev = rhi::rhi_device_init(rhi::BACKEND_VULKAN, 0, 1280, 720, 1024 * 1024, true);
    let mut cmd = rhi::rhi_begin_frame(inout dev);
    let mut b2d = renderer_2d::sprite2d_init(16);
    let v2: cap MutSlice<imgui_rts::UiVertex> = arena.alloc_slice(64);
    let i2: cap MutSlice<u32> = arena.alloc_slice(96);
    let ubo = vram_arena::vram_arena_alloc_aligned(inout dev.arena, 256, vram_arena::GPU_CBUFFER_ALIGNMENT);
    renderer_2d::sprite2d_begin(inout b2d, 1);
    renderer_2d::sprite2d_draw_rect(inout b2d, v2, i2, 0.0, 0.0, 1.0, 1.0, 0xFFFFFFFF);
    renderer_2d::sprite2d_set_texture(inout b2d, inout dev, cmd, v2, i2, ubo, 2);
    renderer_2d::sprite2d_flush(inout b2d, inout dev, cmd, v2, i2, ubo);
    let mut r3d = renderer_3d::r3d_init(64, 96);
    renderer_3d::r3d_begin(inout r3d);
    let _ok = rhi::rhi_end_frame_and_present(dev, inout cmd);
    return if t0 >= 0.0 { 0 } else { 1 };
}
"#;
        std::fs::write(&probe, src).unwrap();
        let (ast_opt, rep) = compile_and_check_project(&probe);
        let _ = std::fs::remove_file(&probe);
        assert_eq!(rep.status, "ok", "v31 probe failed: {:?}", rep.diagnostics);
        let checked = ast_opt.unwrap();
        let c99 = codegen_native::NativeCodegen::emit_c99(&checked);
        assert!(c99.contains("rtsc_time_now_sec"));
        assert!(c99.contains("rtsc_audio_play_wav"));
        assert!(c99.contains("rtsc_decode_png_rgba"));
        assert!(c99.contains("sprite2d_set_texture"));
        assert!(c99.contains("r3d_begin"));
        let llvm = codegen_llvm::LlvmIrCodegen::emit_llvm_ir(&checked);
        assert!(llvm.contains("@rtsc_time_now_sec"));
        assert!(llvm.contains("@rtsc_audio_play_wav"));
        assert!(!llvm.contains("declare float @rtsc_time_now_sec"));
        assert!(!llvm.contains("declare i1 @rtsc_audio_play_wav"));
        assert!(!llvm.contains("ret float 0.016"));
        assert!(llvm.contains("sprite2d_set_texture"));
    }

    #[test]
    fn test_70_v300_version_and_docs_consistency() {
        assert_eq!(diagnostics::COMPILER_VERSION, "2.5.0-rts");
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let doc_files = [
            "README.md",
            "INSTALACAO_E_USO.md",
            "MANUAL_TIPOS_RUSTTS.md",
            "manual_e_matriz_de_regras_da_linguagem_rustts.md",
            "CONTRIBUTING.md",
            "devlog.md",
            "Guia_Interativo_e_Documentacao_RustTS.html",
        ];
        for rel in doc_files {
            let text = std::fs::read_to_string(root.join(rel))
                .unwrap_or_else(|e| panic!("Falha ao ler {}: {}", rel, e));
            assert!(
                text.contains("2.5.0-rts"),
                "Documento '{}' deveria referenciar a versao unificada 2.5.0-rts",
                rel
            );
        }
        let roadmap_rel = "roadmap_mestre_e_arquitetura_rustts_v3_0_0_pro.md";
        if root.join(roadmap_rel).exists() {
            let text = std::fs::read_to_string(root.join(roadmap_rel)).unwrap();
            assert!(
                text.contains("2.5.0-rts"),
                "Documento '{}' deveria referenciar a versao unificada 2.5.0-rts",
                roadmap_rel
            );
        }
        for rel in [
            "README.md",
            "INSTALACAO_E_USO.md",
            "Guia_Interativo_e_Documentacao_RustTS.html",
        ] {
            let text = std::fs::read_to_string(root.join(rel)).unwrap();
            assert!(
                text.contains("demo_2d.rts") && text.contains("spirv-vert"),
                "Guia '{}' deveria documentar demo_2d.rts e --target spirv-vert",
                rel
            );
        }
        let cargo_toml = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
        assert!(
            cargo_toml.contains("version = \"2.5.0-rts\""),
            "Cargo.toml deveria estar na versao 2.5.0-rts"
        );
        for rel in ["README.md", "INSTALACAO_E_USO.md"] {
            let text = std::fs::read_to_string(root.join(rel)).unwrap();
            assert!(
                text.contains("bake-mesh")
                    && text.contains("bake-textures")
                    && text.contains("--verify-parity")
                    && text.contains("combat_godot.rts")
                    && text.contains("--target=godot"),
                "Guia '{}' deveria documentar bake-mesh, bake-textures, --verify-parity e backend Godot 4",
                rel
            );
        }
    }

    struct TempDirGuard(PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    fn find_test_clang() -> Option<PathBuf> {
        if std::process::Command::new("clang").arg("--version").output().is_ok() {
            return Some(PathBuf::from("clang"));
        }
        let candidates = [
            r"C:\Program Files\Microsoft Visual Studio\18\Community\VC\Tools\Llvm\x64\bin\clang.exe",
            r"C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\Llvm\x64\bin\clang.exe",
            r"C:\Program Files\LLVM\bin\clang.exe",
        ];
        candidates.into_iter().map(PathBuf::from).find(|p| p.exists())
    }

    fn compile_and_run_dual(
        rts_path: &Path,
        work_dir: &Path,
        tag: &str,
    ) -> (String, String, Option<(String, String)>) {
        let arena_mb = crate::read_static_arena_mb_from_rts_toml(rts_path);
        let (ast_opt, rep) = compile_and_check_project(rts_path);
        assert_eq!(rep.status, "ok", "[{}] check failed:\n{}", tag, rep.to_human_terminal());
        let checked = ast_opt.expect("AST after check");

        let c99 = codegen_native::NativeCodegen::emit_c99_with_arena_mb(&checked, arena_mb);
        let llvm = codegen_llvm::LlvmIrCodegen::emit_llvm_ir_with_arena_mb(&checked, arena_mb);

        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        let run_outputs = if let Some(clang) = find_test_clang() {
            let c_src = work_dir.join(format!("{}.c", tag));
            let ll_src = work_dir.join(format!("{}.ll", tag));
            let c_exe = work_dir.join(format!("{}_c.exe", tag));
            let ll_exe = work_dir.join(format!("{}_ll.exe", tag));
            std::fs::write(&c_src, c99.as_bytes()).unwrap();
            std::fs::write(&ll_src, llvm.as_bytes()).unwrap();

            let mut c_cmd = std::process::Command::new(&clang);
            c_cmd.args([
                "-std=c11",
                "-O3",
                "-mavx2",
                "-mfma",
                "-Wall",
                "-Wextra",
                "-Werror",
            ])
            .arg(&c_src)
            .arg("-o")
            .arg(&c_exe);
            c_cmd.args(["-luser32", "-lgdi32", "-lwinmm"]);
            let c_comp = c_cmd.output().unwrap();
            assert!(
                c_comp.status.success(),
                "[{}] clang C99 failed:\n{}",
                tag,
                String::from_utf8_lossy(&c_comp.stderr)
            );

            let mut ll_cmd = std::process::Command::new(&clang);
            ll_cmd
                .args(["-x", "ir", "-O3", "-mavx2", "-mfma", "-Wno-override-module"])
                .arg(&ll_src)
                .arg("-o")
                .arg(&ll_exe);
            ll_cmd.args(["-luser32", "-lgdi32", "-lwinmm"]);
            let ll_comp = ll_cmd.output().unwrap();
            assert!(
                ll_comp.status.success(),
                "[{}] clang LLVM IR failed:\n{}",
                tag,
                String::from_utf8_lossy(&ll_comp.stderr)
            );

            let c_run = std::process::Command::new(&c_exe)
                .current_dir(work_dir)
                .env("RTS_SMOKE_TEST", "1")
                .output()
                .unwrap();
            assert!(
                c_run.status.success(),
                "[{}] C99 binary exited non-zero ({:?}): stdout={} stderr={}",
                tag,
                c_run.status.code(),
                String::from_utf8_lossy(&c_run.stdout),
                String::from_utf8_lossy(&c_run.stderr)
            );

            let ll_run = std::process::Command::new(&ll_exe)
                .current_dir(work_dir)
                .env("RTS_SMOKE_TEST", "1")
                .output()
                .unwrap();
            assert!(
                ll_run.status.success(),
                "[{}] LLVM binary exited non-zero ({:?}): stdout={} stderr={}",
                tag,
                ll_run.status.code(),
                String::from_utf8_lossy(&ll_run.stdout),
                String::from_utf8_lossy(&ll_run.stderr)
            );

            Some((
                String::from_utf8_lossy(&c_run.stdout).replace("\r\n", "\n"),
                String::from_utf8_lossy(&ll_run.stdout).replace("\r\n", "\n"),
            ))
        } else {
            None
        };
        #[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
        let run_outputs: Option<(String, String)> = {
            let _ = (work_dir, tag);
            None
        };

        (c99, llvm, run_outputs)
    }

    fn crc32_ieee(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
            }
        }
        !crc
    }

    fn adler32(data: &[u8]) -> u32 {
        let mut s1 = 1u32;
        let mut s2 = 0u32;
        for &b in data {
            s1 = (s1 + b as u32) % 65521;
            s2 = (s2 + s1) % 65521;
        }
        (s2 << 16) | s1
    }

    fn png_chunk(ctype: &[u8; 4], cdata: &[u8], out: &mut Vec<u8>) {
        out.extend_from_slice(&(cdata.len() as u32).to_be_bytes());
        out.extend_from_slice(ctype);
        out.extend_from_slice(cdata);
        let mut crc_in = Vec::with_capacity(4 + cdata.len());
        crc_in.extend_from_slice(ctype);
        crc_in.extend_from_slice(cdata);
        out.extend_from_slice(&crc32_ieee(&crc_in).to_be_bytes());
    }

    fn make_valid_rgba_png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
        let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.push(8); // bit_depth
        ihdr.push(6); // RGBA
        ihdr.push(0);
        ihdr.push(0);
        ihdr.push(0);
        png_chunk(b"IHDR", &ihdr, &mut png);

        let stride = (w as usize) * 4;
        let mut raw_scan = Vec::with_capacity((stride + 1) * h as usize);
        for y in 0..h as usize {
            raw_scan.push(0); // filter None
            raw_scan.extend_from_slice(&rgba[y * stride..(y + 1) * stride]);
        }
        let mut zlib = vec![0x78, 0x01, 0x01]; // zlib + final stored block
        let len = raw_scan.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&raw_scan);
        zlib.extend_from_slice(&adler32(&raw_scan).to_be_bytes());
        png_chunk(b"IDAT", &zlib, &mut png);
        png_chunk(b"IEND", &[], &mut png);
        png
    }

    fn make_synthetic_fbx_7400() -> Vec<u8> {
        fn push_node(out: &mut Vec<u8>, base_off: usize, name: &str, props: &[u8], children: &[u8]) {
            let start = out.len();
            out.extend_from_slice(&[0u8; 12]);
            out.push(name.len() as u8);
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(props);
            out.extend_from_slice(children);
            if !children.is_empty() {
                out.extend_from_slice(&[0u8; 13]);
            }
            let end_off = (base_off + out.len()) as u32;
            let num_props = if props.is_empty() { 0u32 } else { 1u32 };
            let prop_len = props.len() as u32;
            out[start..start + 4].copy_from_slice(&end_off.to_le_bytes());
            out[start + 4..start + 8].copy_from_slice(&num_props.to_le_bytes());
            out[start + 8..start + 12].copy_from_slice(&prop_len.to_le_bytes());
        }
        fn f64_arr_prop(vals: &[f64]) -> Vec<u8> {
            let mut p = vec![b'd'];
            p.extend_from_slice(&(vals.len() as u32).to_le_bytes());
            p.extend_from_slice(&0u32.to_le_bytes());
            p.extend_from_slice(&((vals.len() * 8) as u32).to_le_bytes());
            for v in vals {
                p.extend_from_slice(&v.to_le_bytes());
            }
            p
        }
        fn i32_arr_prop(vals: &[i32]) -> Vec<u8> {
            let mut p = vec![b'i'];
            p.extend_from_slice(&(vals.len() as u32).to_le_bytes());
            p.extend_from_slice(&0u32.to_le_bytes());
            p.extend_from_slice(&((vals.len() * 4) as u32).to_le_bytes());
            for v in vals {
                p.extend_from_slice(&v.to_le_bytes());
            }
            p
        }

        let mut fbx = Vec::new();
        fbx.extend_from_slice(b"Kaydara FBX Binary  \x00\x1a\x00");
        fbx.extend_from_slice(&7400u32.to_le_bytes());

        // Build from inside out so end_offsets match absolute file offsets
        let objects_header_len = 13 + "Objects".len();
        let geom_header_len = 13 + "Geometry".len();
        let geom_base = fbx.len() + objects_header_len;
        let mut geom_children = Vec::new();
        let pos_p = f64_arr_prop(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.5, 0.0]);
        push_node(&mut geom_children, geom_base + geom_header_len, "Vertices", &pos_p, &[]);
        let poly_p = i32_arr_prop(&[0, 1, !2]);
        push_node(
            &mut geom_children,
            geom_base + geom_header_len,
            "PolygonVertexIndex",
            &poly_p,
            &[],
        );

        let norm_hdr_len = 13 + "LayerElementNormal".len();
        let mut norm_children = Vec::new();
        let norm_p = f64_arr_prop(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
        push_node(
            &mut norm_children,
            geom_base + geom_header_len + geom_children.len() + norm_hdr_len,
            "Normals",
            &norm_p,
            &[],
        );
        push_node(
            &mut geom_children,
            geom_base + geom_header_len,
            "LayerElementNormal",
            &[],
            &norm_children,
        );

        let uv_hdr_len = 13 + "LayerElementUV".len();
        let mut uv_children = Vec::new();
        let uv_p = f64_arr_prop(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
        push_node(
            &mut uv_children,
            geom_base + geom_header_len + geom_children.len() + uv_hdr_len,
            "UV",
            &uv_p,
            &[],
        );
        push_node(
            &mut geom_children,
            geom_base + geom_header_len,
            "LayerElementUV",
            &[],
            &uv_children,
        );

        let mut objects_children = Vec::new();
        push_node(&mut objects_children, geom_base, "Geometry", &[], &geom_children);

        let top_base = fbx.len();
        push_node(&mut fbx, top_base, "Objects", &[], &objects_children);
        fbx.extend_from_slice(&[0u8; 13]);
        fbx
    }

    #[test]
    fn test_71_p0_parser_view_struct_sign_compare_and_llvm_bool_if_parity() {
        let dir = std::env::temp_dir().join("rtsc_test_71_parity");
        let _ = std::fs::remove_dir_all(&dir);
        let src_dir = dir.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let _guard = TempDirGuard(dir.clone());

        let sub_rts = src_dir.join("sub_mod.rts");
        std::fs::write(
            &sub_rts,
            r#"
module sub_mod;

pub const TARGET_OK: i32 = 42;

pub @view struct EntityView {
    pub pos_x: cap MutSlice<f32>,
    pub count: usize,
}

@repr_c
pub struct Enemy {
    pub hp: i32,
}

pub fn step_entities(view: EntityView) {
    let mut i: usize = 0;
    while i < view.pos_x.len() && i < view.count {
        view.pos_x[i] = view.pos_x[i] + 2.5;
        i = i + 1;
    }
}

pub fn check_flag(v: i32) -> bool {
    return if v == TARGET_OK { true } else { false };
}
"#,
        )
        .unwrap();

        let main_rts = src_dir.join("main.rts");
        std::fs::write(
            &main_rts,
            r#"
module test_p0_main;
import core.io;
import sub_mod;

pub fn main(arena: cap StaticArena) -> int {
    let px: cap MutSlice<f32> = arena.alloc_slice(4);
    px.fill(1.0);
    let view = sub_mod::EntityView { pos_x: px, count: 4 };
    sub_mod::step_entities(view);

    let enemies: cap MutSlice<sub_mod::Enemy> = arena.alloc_slice(2);
    enemies[0].hp = 99;
    enemies[1].hp = 42;

    let mut cur: i32 = enemies[1].hp;
    let mut const_hit: i32 = 0;
    if cur == sub_mod::TARGET_OK {
        const_hit = 1;
    }

    let s: i32 = -5;
    let u: usize = 3;
    let mut sign_ok: i32 = 0;
    if s < 0 && u > 1 && s < u {
        sign_ok = 1;
    }

    let flag_a: bool = sub_mod::check_flag(cur);
    let flag_b: bool = if const_hit > 0 { flag_a } else { false };

    let ok_val: i32 = if flag_b { 1 } else { 0 };
    let total: i32 = enemies[0].hp + ok_val + const_hit + sign_ok + (view.pos_x[0] as i32);
    io::print_i32("TOTAL=", total);
    return 0;
}
"#,
        )
        .unwrap();

        let (c99, _llvm, run_outs) = compile_and_run_dual(&main_rts, &dir, "t71");
        assert!(c99.contains("sub_mod.rts"), "Expected sub_mod.rts in #line directives");
        assert!(c99.contains("main.rts"), "Expected main.rts in #line directives");
        if let Some((c_out, ll_out)) = run_outs {
            assert_eq!(c_out, ll_out, "C99 and --llvm outputs differ!");
            assert!(c_out.contains("TOTAL=105"), "Unexpected output: {}", c_out);
        }

        let bad_view = r#"
module test.bad_view;
@view
struct MyView {
    buf: cap MutSlice<u32>,
}
struct NestedBad {
    inner: MyView,
}
pub fn leak_view(v: MyView) -> MyView {
    return v;
}
"#;
        let (_ast, rep) = compile_and_check(bad_view, "bad_view.rts");
        assert_eq!(rep.status, "error");
        let e0501 = rep.diagnostics.iter().filter(|d| d.error_code == "RTS-E0501").count();
        assert!(e0501 >= 2, "Expected RTS-E0501 on nested and returned @view, got: {:?}", rep.diagnostics);
    }

    #[test]
    fn test_72_p0_window_input_fs_png_and_static_arena_config() {
        let dir = std::env::temp_dir().join("rtsc_test_72_p0_hal");
        let _ = std::fs::remove_dir_all(&dir);
        let src_dir = dir.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let _guard = TempDirGuard(dir.clone());

        std::fs::write(
            dir.join("rts.toml"),
            "[package]\nname = \"t72\"\nversion = \"2.5.0-rts\"\n\n[memory]\nstatic_arena_mb = 24\n",
        )
        .unwrap();
        let main_rts = src_dir.join("main.rts");
        assert_eq!(crate::read_static_arena_mb_from_rts_toml(&main_rts), 24);

        let rgba = [
            255u8, 10, 20, 255, // (0,0) -> 0xFFFF0A14
            0, 255, 0, 128,     // (1,0) -> 0x8000FF00
            10, 20, 255, 255,   // (0,1) -> 0xFF0A14FF
            200, 150, 100, 255, // (1,1) -> 0xFFC89664
        ];
        std::fs::write(dir.join("probe.png"), make_valid_rgba_png(2, 2, &rgba)).unwrap();

        std::fs::write(
            &main_rts,
            r#"
module test_p0_hal;
import core.io;
import core.mem;
import core.math;

pub fn main(
    arena: cap StaticArena,
    win: cap WindowHost,
    inp: cap InputDevice,
    fs: cap FileSystem
) -> int {
    let cap_b: usize = arena.capacity_bytes();
    let scratch: cap MutSlice<u8> = arena.alloc_slice(256);
    let used_b: usize = arena.used_bytes();

    let _okw: bool = win.open_headless(320, 240, 2);
    win.set_cursor_locked(true);
    win.set_cursor_visible(false);
    let fb: cap MutSlice<u32> = arena.alloc_slice(4);
    fb.fill(0xFF112233);
    win.draw_rect(0, 0, 10, 10, 0xFF00FF00);
    win.draw_text_scaled(4, 4, 2, 0xFFFFFFFF, "HUD");
    win.draw_blit_rgba(0, 0, 2, 2, fb);
    let _p: bool = win.poll_events();

    inp.poll();
    let _dx: i32 = inp.mouse_dx();
    let _dy: i32 = inp.mouse_dy();
    let _wh: i32 = inp.mouse_wheel_delta();
    let _rd: bool = inp.mouse_right_down();
    let _rc: bool = inp.mouse_right_clicked();

    let w_txt: bool = fs.write_text("note.txt", "hello-v221");
    let ex: bool = fs.exists("note.txt");
    let fsz: u64 = fs.file_size("note.txt");
    let rd_n: usize = fs.read_text("note.txt", scratch);

    let bin_w: cap MutSlice<u8> = arena.alloc_slice(4);
    bin_w[0] = 77;
    bin_w[1] = 88;
    bin_w[2] = 99;
    bin_w[3] = 111;
    let _bw: bool = fs.write_raw_slice("bin.dat", bin_w);
    let bin_r: cap MutSlice<u8> = arena.alloc_slice(4);
    let br_n: usize = fs.read_raw_slice("bin.dat", bin_r);
    let list_n: usize = fs.list_dir(".", scratch);

    let img_px: cap MutSlice<u32> = arena.alloc_slice(4);
    let img_dims: cap MutSlice<u32> = arena.alloc_slice(2);
    let png_ok: bool = fs.load_image_rgba("probe.png", img_px, img_dims);

    let f_val: f32 = mem::f32_from_bits(0x3F800000);
    let bits: u32 = mem::f32_to_bits(f_val);
    let m_val: f32 = math::asin(0.5) + math::acos(0.5) + math::atan(1.0) + math::exp(0.0) + math::log(1.0) + math::pow(2.0, 3.0);

    win.close();

    if cap_b >= 25165824 && used_b >= 256 && w_txt && ex && fsz == 10 && rd_n == 10
       && br_n == 4 && bin_r[2] == 99 && list_n > 0 && png_ok
       && img_dims[0] == 2 && img_dims[1] == 2
       && img_px[0] == 0xFFFF0A14 && img_px[1] == 0x8000FF00
       && img_px[2] == 0xFF0A14FF && img_px[3] == 0xFFC89664
       && bits == 0x3F800000 && m_val > 9.0 {
        io::println("OK_P0");
        return 0;
    }
    return 1;
}
"#,
        )
        .unwrap();

        let (_c99, _llvm, run_outs) = compile_and_run_dual(&main_rts, &dir, "t72");
        if let Some((c_out, ll_out)) = run_outs {
            assert_eq!(c_out, ll_out, "C99 and --llvm outputs differ!");
            assert!(c_out.contains("OK_P0"), "Expected OK_P0, got:\n{}", c_out);
        }
    }

    #[test]
    fn test_73_p1_audio_mixer_mic_cut_network_and_pbr_rhi() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let dir = root.join("build").join("_rtsc_test_73");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = TempDirGuard(dir.clone());

        let main_rts = dir.join("main.rts");
        std::fs::write(
            &main_rts,
            r#"
module test_p1_main;
import core.io;
import engine.gpu.rhi;
import engine.gpu.vram_arena;

pub fn main(
    arena: cap StaticArena,
    audio: cap AudioDevice,
    mic: cap AudioInput,
    net: cap NetworkSocket
) -> int {
    let wav_ok: bool = audio.write_synth_wav("sfx_t73.wav", 44100, 1024, 1);
    let mix_ok: bool = audio.mixer_init(44100);
    let ld_ok: bool = audio.mixer_load_wav(0, "sfx_t73.wav");
    let ch: i32 = audio.mixer_play(0, 0.85, 0.2, 2200.0, false);
    audio.mixer_set_channel(ch, 0.9, -0.3, 1800.0);
    let st_buf: cap MutSlice<i16> = arena.alloc_slice(64);
    let mixed_n: usize = audio.mixer_mix_frame(st_buf);
    audio.mixer_stop_channel(ch);

    let mut non_zero_pcm: bool = false;
    let mut k: usize = 0;
    while k < mixed_n {
        if st_buf[k] != 0 {
            non_zero_pcm = true;
        }
        k = k + 1;
    }

    let mic_ok: bool = mic.open(16000);
    let pcm_buf: cap MutSlice<i16> = arena.alloc_slice(8);
    pcm_buf.fill(1234);
    mic.set_muted(true);
    let muted_chk: bool = mic.is_muted();
    let mic_rd: usize = mic.read_pcm(pcm_buf);
    mic.close();

    let mut port_a: u16 = 45320;
    let mut s_rx: i32 = -1;
    while port_a < 45340 && s_rx < 0 {
        s_rx = net.udp_bind(port_a);
        if s_rx < 0 { port_a = port_a + 1; }
    }
    let mut port_b: u16 = port_a + 1;
    let mut s_tx: i32 = -1;
    while port_b < 45350 && s_tx < 0 {
        s_tx = net.udp_bind(port_b);
        if s_tx < 0 { port_b = port_b + 1; }
    }

    let pkt_tx: cap MutSlice<u8> = arena.alloc_slice(4);
    pkt_tx[0] = 70;
    pkt_tx[1] = 79;
    pkt_tx[2] = 68;
    pkt_tx[3] = 86;
    let sent_n: i32 = net.udp_send_to(s_tx, "127.0.0.1", port_a, pkt_tx);

    let pkt_rx: cap MutSlice<u8> = arena.alloc_slice(16);
    let sender_ip: cap MutSlice<u8> = arena.alloc_slice(32);
    let mut recv_n: i32 = -1;
    let mut tries: u32 = 0;
    while tries < 200 && recv_n <= 0 {
        recv_n = net.udp_recv_from(s_rx, pkt_rx, sender_ip);
        tries = tries + 1;
    }
    net.close_socket(s_rx);
    net.close_socket(s_tx);

    let mut dev = rhi::rhi_device_init(rhi::BACKEND_VULKAN, 0, 320, 240, 1048576, false);
    let mut cmd = rhi::rhi_begin_frame(inout dev);
    let ubo = vram_arena::vram_arena_alloc_aligned(inout dev.arena, 256, vram_arena::GPU_CBUFFER_ALIGNMENT);
    rhi::rhi_cmd_bind_pipeline(cmd, rhi::PIPELINE_PBR_3D);
    rhi::rhi_cmd_bind_pbr_textures(cmd, 1, 2, 3, 4);
    rhi::rhi_cmd_bind_lights(cmd, ubo);
    rhi::rhi_cmd_bind_bones(cmd, ubo);
    rhi::rhi_cmd_draw_indexed_instanced(cmd, 36, 1, 0, 0, 0);
    let _pbr_ok = rhi::rhi_end_frame_and_present(dev, inout cmd);

    if wav_ok && mix_ok && ld_ok && ch >= 0 && mixed_n == 64 && non_zero_pcm
       && mic_ok && muted_chk && mic_rd == 0 && pcm_buf[0] == 0 && pcm_buf[7] == 0
       && s_rx >= 0 && s_tx >= 0 && sent_n == 4 && recv_n == 4
       && pkt_rx[0] == 70 && pkt_rx[1] == 79 && pkt_rx[2] == 68 && pkt_rx[3] == 86 {
        io::println("OK_P1");
        return 0;
    }
    return 1;
}
"#,
        )
        .unwrap();

        let (c99, llvm, run_outs) = compile_and_run_dual(&main_rts, &dir, "t73");
        assert!(c99.contains("rtsc_vk_cmd_bind_pbr_textures"));
        assert!(llvm.contains("@rtsc_vk_cmd_bind_pbr_textures"));
        if let Some((c_out, ll_out)) = run_outs {
            assert!(c_out.contains("OK_P1"), "Expected OK_P1 in C99, got:\n{}", c_out);
            assert!(ll_out.contains("OK_P1"), "Expected OK_P1 in --llvm, got:\n{}", ll_out);
        }

        let cap_viol = r#"
module test.p1_cap_sec;
pub fn illegal_calls(arena: cap StaticArena, wrong_mic: cap AudioDevice, wrong_net: cap FileSystem) {
    let forged_mic = AudioInput::new();
    let forged_net = NetworkSocket::new();
    let pcm: cap MutSlice<i16> = arena.alloc_slice(4);
    let _r = wrong_mic.read_pcm(pcm);
    let _s = wrong_net.udp_bind(9999);
    let _u = forged_mic;
    let _v = forged_net;
}
"#;
        let (_ast, rep) = compile_and_check(cap_viol, "p1_cap_sec.rts");
        assert_eq!(rep.status, "error");
        let e0404 = rep.diagnostics.iter().filter(|d| d.error_code == "RTS-E0404").count();
        let e0402 = rep.diagnostics.iter().filter(|d| d.error_code == "RTS-E0402").count();
        assert!(e0404 >= 2, "Forgery AudioInput::new/NetworkSocket::new should trigger RTS-E0404: {:?}", rep.diagnostics);
        assert!(e0402 >= 2, "Wrong caps for AudioInput/NetworkSocket methods should trigger RTS-E0402: {:?}", rep.diagnostics);
    }

    #[test]
    fn test_74_stdlib_modules_check_and_run() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let dir = root.join("build").join("_rtsc_test_74");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = TempDirGuard(dir.clone());

        let main_rts = dir.join("main.rts");
        std::fs::write(
            &main_rts,
            r#"
module test_stdlib_main;
import core.io;
import core.mem;
import tools.json;
import tools.collections;
import tools.threads;
import tools.zpmesh;
import tools.diagnostics;

fn write_u32_le(buf: cap MutSlice<u8>, off: usize, v: u32) {
    buf[off + 0] = (v & 0xFF) as u8;
    buf[off + 1] = ((v >> 8) & 0xFF) as u8;
    buf[off + 2] = ((v >> 16) & 0xFF) as u8;
    buf[off + 3] = ((v >> 24) & 0xFF) as u8;
}

pub fn main(arena: cap StaticArena, fs: cap FileSystem) -> int {
    // 1. engine.json
    let mut jw = json::json_writer_new();
    json::json_push_i32(inout jw, "credits", 750);
    json::json_push_bool(inout jw, "alive", true);
    json::json_push_str(inout jw, "zone", "ALPHA");
    let finished: str256 = json::json_finish(inout jw);
    let jbuf: cap MutSlice<u8> = arena.alloc_slice(256);
    let mut ji: usize = 0;
    let jlen: usize = finished.len();
    let jstr_p: str = finished.as_str();
    while ji < jlen {
        jbuf[ji] = mem::str_byte(jstr_p, ji);
        ji = ji + 1;
    }
    let parsed_credits: i32 = json::json_get_i32(jbuf, jlen, "credits", -1);
    let parsed_alive: bool = json::json_get_bool(jbuf, jlen, "alive", false);

    // 2. engine.collections
    let v_mem: cap MutSlice<u32> = arena.alloc_slice(8);
    let mut vec = collections::ArenaVecU32 { data: v_mem, len: 0, capacity: 8 };
    let _p1 = collections::vec_u32_push(inout vec, 100);
    let _p2 = collections::vec_u32_push(inout vec, 250);
    let v_pop: u32 = collections::vec_u32_pop(inout vec, 0);

    let q_mem: cap MutSlice<u32> = arena.alloc_slice(4);
    let mut q = collections::ArenaQueueU32 { data: q_mem, head: 0, tail: 0, count: 0, capacity: 4 };
    let _qp = collections::queue_u32_push(inout q, 42);
    let q_pop: u32 = collections::queue_u32_pop(inout q, 0);

    let mk: cap MutSlice<u32> = arena.alloc_slice(8);
    let mv: cap MutSlice<u32> = arena.alloc_slice(8);
    let mu: cap MutSlice<u8> = arena.alloc_slice(8);
    let mut mp = collections::ArenaMapU32 { keys: mk, vals: mv, used: mu, capacity: 8 };
    collections::map_u32_init(inout mp);
    let _mi = collections::map_u32_insert(inout mp, 77, 999);
    let mp_val: u32 = collections::map_u32_get(mp, 77, 0);

    // 3. engine.threads
    let wc: u32 = threads::parallel_worker_count(2);
    let rng = threads::parallel_chunk_range(100, 0, 2);

    // 4. engine.zpmesh
    let zp: cap MutSlice<u8> = arena.alloc_slice(128);
    write_u32_le(zp, 0, zpmesh::MAGIC_ZPM2);
    write_u32_le(zp, 4, 2);
    write_u32_le(zp, 12, 1);
    write_u32_le(zp, 52, (zpmesh::zpmesh_f32_to_q16(1.5)) as u32);
    let zh = zpmesh::zpmesh_parse_v2_header(zp, 128);
    let zv = zpmesh::zpmesh_read_vertex_v2(zp, 128, 0);

    // 5. engine.diagnostics
    let d_none = diagnostics::error_registrar_se_houver(fs, diagnostics::error_none(), "logs/no_err.json");
    let no_err_ex: bool = fs.exists("logs/no_err.json");
    let bad = diagnostics::DiagErrorInfo {
        code: diagnostics::ERR_ASSET,
        stage: str64::from("load"),
        message: str128::from("missing"),
        detail: str128::from("wall"),
    };
    let d_err = diagnostics::error_registrar_se_houver(fs, bad, "logs/err.json");
    let err_ex: bool = fs.exists("logs/err.json");
    let err_buf: cap MutSlice<u8> = arena.alloc_slice(256);
    let err_len: usize = fs.read_text("logs/err.json", err_buf);
    let parsed_code: i32 = json::json_get_i32(err_buf, err_len, "code", -1);

    // 6. Regressao de sequencias de escape em literais de string (C99 vs --llvm)
    let esc_s: str = "\"a\nb\tc\\d\"";
    let esc_ok: bool = mem::str_len(esc_s) == 9
        && mem::str_byte(esc_s, 0) == 34
        && mem::str_byte(esc_s, 2) == 10
        && mem::str_byte(esc_s, 4) == 9
        && mem::str_byte(esc_s, 6) == 92
        && mem::str_byte(esc_s, 8) == 34;

    if parsed_credits == 750 && parsed_alive
       && v_pop == 250 && q_pop == 42 && mp_val == 999
       && wc >= 1 && rng.start == 0 && rng.end == 50
       && zh.magic == zpmesh::MAGIC_ZPM2 && zh.vertex_count == 1 && zv.pos.x > 1.4 && zv.pos.x < 1.6
       && !d_none && !no_err_ex && d_err && err_ex && parsed_code == diagnostics::ERR_ASSET
       && esc_ok {
        io::println("OK_STDLIB");
        return 0;
    }
    return 1;
}
"#,
        )
        .unwrap();

        let (_c99, _llvm, run_outs) = compile_and_run_dual(&main_rts, &dir, "t74");
        if let Some((c_out, ll_out)) = run_outs {
            let c_clean: String = c_out
                .lines()
                .filter(|l| !l.starts_with("[MULTICORE] "))
                .map(|l| format!("{}\n", l))
                .collect();
            assert_eq!(c_clean, ll_out, "C99 and --llvm outputs differ!");
            assert!(
                ll_out.contains("OK_STDLIB"),
                "Expected OK_STDLIB, got c_out:\n{}\nll_out:\n{}",
                c_out,
                ll_out
            );
        }
    }

    #[test]
    fn test_75_native_tools_bake_mesh_and_bake_textures() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let dir = root.join("build").join("_rtsc_test_75_tools");
        let _ = std::fs::remove_dir_all(&dir);
        let tex_sub = dir.join("textures").join("props");
        std::fs::create_dir_all(&tex_sub).unwrap();
        let _guard = TempDirGuard(dir.clone());

        // 1. inflate_zlib stored block check
        let payload = b"RUSTTS_ZLIB";
        let mut z = vec![0x78, 0x01, 0x01];
        z.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(payload.len() as u16)).to_le_bytes());
        z.extend_from_slice(payload);
        z.extend_from_slice(&adler32(payload).to_be_bytes());
        assert_eq!(crate::bake_mesh::inflate_zlib(&z).unwrap(), payload);

        // 2. FBX 7400 -> .zpmesh v2
        let fbx_path = dir.join("tri.fbx");
        let zp_path = dir.join("tri.zpmesh");
        std::fs::write(&fbx_path, make_synthetic_fbx_7400()).unwrap();
        let m_rep = crate::bake_mesh::bake_fbx_to_zpmesh(&fbx_path, &zp_path).unwrap();
        assert_eq!(m_rep.vertices, 3);
        assert_eq!(m_rep.triangles, 1);

        // 2b. Validate pure .rts FBX -> .zpmesh v2 converter (`tools.fbx_to_zpmesh`) and texture packer (`tools.pack_textures`) in C99 and --llvm
        let rts_conv_main = dir.join("test_rts_tools.rts");
        std::fs::write(
            &rts_conv_main,
            r#"
module test.pure_rts_tools;
import core.io;
import tools.zpmesh;
import tools.fbx_to_zpmesh;
import tools.pack_textures;

pub fn main(arena: cap StaticArena, fs: cap FileSystem) -> i32 {
    let fbx_buf: cap MutSlice<u8> = arena.alloc_slice(4096);
    let scratch: cap MutSlice<u8> = arena.alloc_slice(4096);
    let pos_f: cap MutSlice<f32> = arena.alloc_slice(128);
    let norm_f: cap MutSlice<f32> = arena.alloc_slice(128);
    let uv_f: cap MutSlice<f32> = arena.alloc_slice(128);
    let poly_i: cap MutSlice<i32> = arena.alloc_slice(128);
    let v_px: cap MutSlice<f32> = arena.alloc_slice(64);
    let v_py: cap MutSlice<f32> = arena.alloc_slice(64);
    let v_pz: cap MutSlice<f32> = arena.alloc_slice(64);
    let v_nx: cap MutSlice<f32> = arena.alloc_slice(64);
    let v_ny: cap MutSlice<f32> = arena.alloc_slice(64);
    let v_nz: cap MutSlice<f32> = arena.alloc_slice(64);
    let v_u: cap MutSlice<f32> = arena.alloc_slice(64);
    let v_v: cap MutSlice<f32> = arena.alloc_slice(64);
    let v_tx: cap MutSlice<f32> = arena.alloc_slice(64);
    let v_ty: cap MutSlice<f32> = arena.alloc_slice(64);
    let v_tz: cap MutSlice<f32> = arena.alloc_slice(64);
    let v_tw: cap MutSlice<f32> = arena.alloc_slice(64);
    let t1x: cap MutSlice<f32> = arena.alloc_slice(64);
    let t1y: cap MutSlice<f32> = arena.alloc_slice(64);
    let t1z: cap MutSlice<f32> = arena.alloc_slice(64);
    let t2x: cap MutSlice<f32> = arena.alloc_slice(64);
    let t2y: cap MutSlice<f32> = arena.alloc_slice(64);
    let t2z: cap MutSlice<f32> = arena.alloc_slice(64);
    let inds: cap MutSlice<u32> = arena.alloc_slice(128);
    let out_zp: cap MutSlice<u8> = arena.alloc_slice(4096);

    let rep: fbx_to_zpmesh::FbxConvertReport = fbx_to_zpmesh::fbx_convert_file_to_zpmesh_v2(
        fs,
        "tri.fbx",
        "tri_from_rts.zpmesh",
        fbx_buf,
        scratch,
        pos_f,
        norm_f,
        uv_f,
        poly_i,
        v_px, v_py, v_pz,
        v_nx, v_ny, v_nz,
        v_u, v_v,
        v_tx, v_ty, v_tz, v_tw,
        t1x, t1y, t1z,
        t2x, t2y, t2z,
        inds,
        out_zp
    );

    let hdr: zpmesh::ZpmeshV2Header = zpmesh::zpmesh_parse_v2_header(out_zp, rep.bytes_written as usize);
    let v1: zpmesh::ZpmeshVertex = zpmesh::zpmesh_read_vertex_v2(out_zp, rep.bytes_written as usize, 1);

    // Pure .rts texture AO baker check
    let c_buf: cap MutSlice<u32> = arena.alloc_slice(16);
    let ao_buf: cap MutSlice<u32> = arena.alloc_slice(16);
    let atlas: cap MutSlice<u32> = arena.alloc_slice(16);
    c_buf[0] = 0xFFC86432;
    ao_buf[0] = 0xFF000000;
    let packed_n: usize = pack_textures::pack_pbr_color_ao_layer(c_buf, ao_buf, true, 1, atlas, 0);

    if rep.ok && rep.vertex_count == 3 && rep.triangle_count == 1
       && hdr.magic == zpmesh::MAGIC_ZPM2 && hdr.vertex_count == 3
       && v1.pos.x > 0.99 && v1.pos.x < 1.01
       && packed_n == 1 && atlas[0] == 0xFF462312 {
        io::println("OK_PURE_RTS_TOOLS");
        return 0;
    }
    return 1;
}
"#,
        )
        .unwrap();
        let (_c99_t, _llvm_t, outs_t) = compile_and_run_dual(&rts_conv_main, &dir, "t75_rts");
        if let Some((c_o, ll_o)) = outs_t {
            assert_eq!(c_o, ll_o);
            assert!(ll_o.contains("OK_PURE_RTS_TOOLS"), "Got:\n{}", ll_o);
        }

        let zp_bytes = std::fs::read(&zp_path).unwrap();
        assert!(zp_bytes.len() >= 52 + 3 * 60 + 3 * 4);
        let magic = u32::from_le_bytes(zp_bytes[0..4].try_into().unwrap());
        let ver = u32::from_le_bytes(zp_bytes[4..8].try_into().unwrap());
        let vcnt = u32::from_le_bytes(zp_bytes[12..16].try_into().unwrap());
        let icnt = u32::from_le_bytes(zp_bytes[16..20].try_into().unwrap());
        let v1_x_q16 = i32::from_le_bytes(zp_bytes[52 + 60..52 + 64].try_into().unwrap());
        assert_eq!(magic, crate::bake_mesh::MAGIC_ZPM2);
        assert_eq!(ver, 2);
        assert_eq!(vcnt, 3);
        assert_eq!(icnt, 3);
        assert_eq!(v1_x_q16, 65536);

        // 3. Recursive bake_textures_dir (Color + AmbientOcclusion)
        // Color = (200, 100, 50, 255), AO = 0 => 0.35 * Color = (70, 35, 18, 255) = 0xFF462312
        let color_px = [200u8, 100, 50, 255, 200, 100, 50, 255, 200, 100, 50, 255, 200, 100, 50, 255];
        let ao_px = [0u8, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 255, 255, 255, 255, 255];
        std::fs::write(
            tex_sub.join("wall_Color.png"),
            make_valid_rgba_png(2, 2, &color_px),
        )
        .unwrap();
        std::fs::write(
            tex_sub.join("wall_AmbientOcclusion.png"),
            make_valid_rgba_png(2, 2, &ao_px),
        )
        .unwrap();

        let baked_rts = dir.join("baked_tex.rts");
        let t_rep = crate::bake_textures::bake_textures_dir(&dir.join("textures"), &baked_rts).unwrap();
        assert_eq!(t_rep.textures_baked, 1);
        assert_eq!(t_rep.pixels_total, 4);
        let rts_text = std::fs::read_to_string(&baked_rts).unwrap();
        assert!(rts_text.contains("WALL_W: u32 = 2"));
        assert!(rts_text.contains("0xFF462312"), "Expected AO=0 shaded pixel in:\n{}", rts_text);
        assert!(rts_text.contains("0xFFC86432"), "Expected AO=255 pixel in:\n{}", rts_text);
    }

    #[test]
    fn test_76_godot_gdextension_and_custom_module_codegen() {
        // 1. GBNF formal grammar includes Godot 4 attributes
        let gbnf = crate::gbnf_exporter::export_rustts_gbnf();
        assert!(gbnf.contains("@godot_node"), "GBNF missing @godot_node");
        assert!(gbnf.contains("@godot_impl"), "GBNF missing @godot_impl");
        assert!(gbnf.contains("@gdexport"), "GBNF missing @gdexport");

        // 2. Compile & validate examples/combat_godot.rts
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let godot_example = root.join("examples").join("combat_godot.rts");
        let (mod_opt, rep) = compile_and_check_project(&godot_example);
        assert_eq!(
            rep.status, "ok",
            "combat_godot.rts check failed: {:?}",
            rep.diagnostics
        );
        let module = mod_opt.expect("Valid AST from combat_godot.rts");

        // 3. Semantic capability check: mutating self under cap Read<KinematicMover> triggers RTS-E0402
        let bad_godot = r#"
module test.godot_sec;
@godot_node(base = "CharacterBody3D", category = "Movement")
struct GuardNode {
    @gdexport
    speed: f32,
}
@godot_impl(GuardNode)
pub fn illegal_write(self: cap Read<GuardNode>, delta: f32) {
    self.speed = delta;
}
"#;
        let (_bad_ast, bad_rep) = compile_and_check(bad_godot, "bad_godot.rts");
        assert_eq!(bad_rep.status, "error");
        assert!(
            bad_rep.diagnostics.iter().any(|d| d.error_code == "RTS-E0402"),
            "Expected RTS-E0402 when mutating Read<GuardNode>, got: {:?}",
            bad_rep.diagnostics
        );

        // 4. GDExtension output (--target=godot)
        let ext = crate::codegen_godot::GodotCodegen::emit_godot_extension(&module);
        assert_eq!(ext.classes.len(), 1);
        let cls = &ext.classes[0];
        assert_eq!(cls.class_name, "KinematicMover");
        assert!(cls.header_code.contains("GDCLASS(KinematicMover, CharacterBody3D);"));
        assert!(cls.header_code.contains("<godot_cpp/classes/character_body3d.hpp>"));
        assert!(cls.header_code.contains("compute_effective_speed(float friction) const;"));
        assert!(cls.header_code.contains("void apply_impulse(float boost);"));
        assert!(cls.source_code.contains("ClassDB::bind_method(D_METHOD(\"compute_effective_speed\", \"friction\"), &KinematicMover::compute_effective_speed);"));
        assert!(cls.source_code.contains("ADD_PROPERTY(PropertyInfo(Variant::FLOAT, \"base_speed\", PROPERTY_HINT_RANGE, \"1.0,20.0,0.5\"), \"set_base_speed\", \"get_base_speed\");"));
        assert!(cls.source_code.contains("Math::clamp("));
        assert!(ext.register_types_cpp.contains("GDREGISTER_CLASS(KinematicMover);"));
        assert!(ext.register_types_cpp.contains("<gdextension_interface.h>"));
        assert!(ext.register_types_cpp.contains("godot::GDExtensionBinding::InitObject"));
        assert!(ext.sconstruct.contains("godot-cpp/SConstruct"));
        assert!(ext.sconstruct.contains("SharedLibrary"));
        assert!(ext.gdextension_manifest.contains("compatibility_minimum = \"4.2\""));
        assert!(ext.gdextension_manifest.contains("entry_symbol = \"game_godot_movement_library_init\""));

        // 5. Custom Engine Module output (--target=godot-module)
        let gmod = crate::codegen_godot::GodotCodegen::emit_godot_module(&module);
        assert_eq!(gmod.classes.len(), 1);
        assert!(gmod.classes[0].header_code.contains("\"scene/3d/physics/character_body_3d.h\""));
        assert!(gmod.register_types_h.contains("\"modules/register_module_types.h\""));
        assert!(gmod.register_types_cpp.contains("ClassDB::register_class<KinematicMover>();"));
        assert!(gmod.scsub.contains("add_source_files"));
        assert!(gmod.config_py.contains("def can_build("));

        // 6. Fallback RefCounted static helper generation when module has no @godot_node
        let util_src = r#"
module demo.helpers;
pub fn triple_val(x: i32) -> i32 {
    return x * 3;
}
"#;
        let (util_ast, util_rep) = compile_and_check(util_src, "helpers.rts");
        assert_eq!(util_rep.status, "ok");
        let util_ext = crate::codegen_godot::GodotCodegen::emit_godot_extension(&util_ast.unwrap());
        assert_eq!(util_ext.classes.len(), 1);
        assert!(util_ext.classes[0].header_code.contains(": public RefCounted"));
        assert!(util_ext.classes[0].header_code.contains("static int32_t triple_val(int32_t x);"));
        assert!(util_ext.classes[0].source_code.contains("ClassDB::bind_static_method(\"DemoHelpersExtension\", D_METHOD(\"triple_val\", \"x\"), &DemoHelpersExtension::triple_val);"));
    }

    #[test]
    fn test_77_llvm_u32_return_sign_ext_math_min_max_tanh_and_undef_fn_check() {
        // 1. Static check must reject undefined function calls with RTS-E0301 (§17.2, §19.4)
        let bad_undef = r#"
module test.undef_fn;
pub fn main() -> i32 {
    let x: i32 = funcao_inexistente(10);
    return x;
}
"#;
        let (_ast, rep) = compile_and_check(bad_undef, "undef_fn.rts");
        assert_eq!(rep.status, "error");
        assert!(
            rep.diagnostics.iter().any(|d| d.error_code == "RTS-E0301"),
            "Expected RTS-E0301 on undefined function call, got: {:?}",
            rep.diagnostics
        );

        let bad_math = r#"
module test.undef_math;
pub fn main() -> i32 {
    let y: f32 = math::funcao_inexistente(1.0);
    return y as i32;
}
"#;
        let (_ast2, rep2) = compile_and_check(bad_math, "undef_math.rts");
        assert_eq!(rep2.status, "error");
        assert!(
            rep2.diagnostics.iter().any(|d| d.error_code == "RTS-E0301"),
            "Expected RTS-E0301 on undefined math::* call, got: {:?}",
            rep2.diagnostics
        );

        // 2. Dual C99 / --llvm execution test for u32 bit-31 sign extension (§16) and math::min/max/tanh/atan2 (§17.1, §18.3)
        let dir = std::env::temp_dir().join("rtsc_test_77_u32_math");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = TempDirGuard(dir.clone());

        let main_rts = dir.join("main.rts");
        std::fs::write(
            &main_rts,
            r#"
module test.u32_and_math;

struct PixelHolder {
    color: u32,
}

fn make_argb_high_bit() -> u32 {
    return 0xFF204060;
}

pub fn main() -> i32 {
    let bg: u32 = 0xFF204060;
    let res: u32 = make_argb_high_bit();
    let holder: PixelHolder = PixelHolder { color: make_argb_high_bit() };

    let eq_fn: bool = (res == bg);
    let eq_fld: bool = (holder.color == bg);
    let zext_fn_ok: bool = (((res as u64) >> 32) == 0);
    let zext_fld_ok: bool = (((holder.color as u64) >> 32) == 0);

    let mn: f32 = math::min(2.5, 7.5);
    let mx: f32 = math::max(2.5, 7.5);
    let th: f32 = math::tanh(1.0);
    let at2: f32 = math::atan2(1.0, 1.0);

    let math_ok: bool = (mn > 2.49 && mn < 2.51)
        && (mx > 7.49 && mx < 7.51)
        && (th > 0.75 && th < 0.77)
        && (at2 > 0.78 && at2 < 0.79);

    if eq_fn && eq_fld && zext_fn_ok && zext_fld_ok && math_ok {
        io::println("OK_U32_AND_MATH");
        return 0;
    }
    return 1;
}
"#,
        )
        .unwrap();

        let (_c99, _llvm, run_outs) = compile_and_run_dual(&main_rts, &dir, "t77");
        if let Some((c_out, ll_out)) = run_outs {
            assert_eq!(c_out, ll_out, "C99 and --llvm outputs differ!");
            assert!(
                ll_out.contains("OK_U32_AND_MATH"),
                "Expected OK_U32_AND_MATH, got:\n{}",
                ll_out
            );
        }
    }

    #[test]
    fn test_78_audio_submit_pcm_fs_write_raw_len_and_net_partial_send_ephemeral_port() {
        let dir = std::env::temp_dir().join("rtsc_test_78_hal_net");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = TempDirGuard(dir.clone());

        let main_rts = dir.join("main.rts");
        std::fs::write(
            &main_rts,
            r#"
module test.hal_net_p0;

pub fn main(
    arena: cap StaticArena,
    win: cap WindowHost,
    fs: cap FileSystem,
    audio: cap AudioDevice,
    net: cap NetworkSocket
) -> i32 {
    let _opened: bool = win.open_headless(320, 240, 2);
    let nh: u64 = win.native_handle();

    // 1. AudioDevice::mixer_submit_pcm
    let _a_ok: bool = audio.mixer_init(44100);
    let pcm_sl: cap MutSlice<i16> = arena.alloc_slice(64);
    let n_mixed: u64 = audio.mixer_mix_frame(pcm_sl);
    let sub_ok: bool = audio.mixer_submit_pcm(pcm_sl, 32);
    let sub_ov: bool = audio.mixer_submit_pcm(pcm_sl, 40);

    // 2. FileSystem::write_raw_len partial slice write
    let raw_sl: cap MutSlice<u8> = arena.alloc_slice(16);
    raw_sl[0] = 65;
    raw_sl[1] = 66;
    raw_sl[2] = 67;
    raw_sl[3] = 68;
    raw_sl[4] = 69;
    raw_sl[5] = 90;
    let w_ok: bool = fs.write_raw_len("partial_5.bin", raw_sl, 5);
    let w_ov: bool = fs.write_raw_len("partial_bad.bin", raw_sl, 32);
    let f_sz: u64 = fs.file_size("partial_5.bin");

    // 3. NetworkSocket ephemeral port (udp_bind(0)), local_port, udp_send_to_len, udp_last_peer_port
    let s_rx: i32 = net.udp_bind(0);
    let s_tx: i32 = net.udp_bind(0);
    let rx_port: u16 = net.local_port(s_rx);
    let tx_port: u16 = net.local_port(s_tx);

    let pkt_sl: cap MutSlice<u8> = arena.alloc_slice(64);
    pkt_sl[0] = 0x5A;
    pkt_sl[1] = 0x50;
    pkt_sl[2] = 0x07;
    pkt_sl[3] = 0xFF;
    let sent: i32 = net.udp_send_to_len(s_tx, "127.0.0.1", rx_port, pkt_sl, 3);
    let sent_bad: i32 = net.udp_send_to_len(s_tx, "127.0.0.1", rx_port, pkt_sl, 100);

    let rbuf_sl: cap MutSlice<u8> = arena.alloc_slice(64);
    let sip_sl: cap MutSlice<u8> = arena.alloc_slice(32);
    let sp_sl: cap MutSlice<u16> = arena.alloc_slice(2);

    let mut got: i32 = -1;
    let mut tries: i32 = 0;
    while tries < 200000 && got <= 0 {
        got = net.udp_recv_from_peer(s_rx, rbuf_sl, sip_sl, sp_sl);
        tries = tries + 1;
    }
    let peer_p: u16 = net.udp_last_peer_port(s_rx);
    net.close_socket(s_rx);
    net.close_socket(s_tx);

    if nh == 0 && n_mixed == 64 && sub_ok && !sub_ov
       && w_ok && !w_ov && f_sz == 5
       && rx_port > 0 && tx_port > 0
       && sent == 3 && sent_bad == -1
       && got == 3 && rbuf_sl[0] == 0x5A && rbuf_sl[2] == 0x07 && rbuf_sl[3] == 0
       && peer_p == tx_port && sp_sl[0] == tx_port {
        io::println("OK_HAL_NET_P0");
        return 0;
    }
    io::print_i32("FAIL_NH: ", nh as i32);
    io::print_i32("FAIL_NMIX: ", n_mixed as i32);
    io::print_i32("FAIL_SUB: ", if sub_ok && !sub_ov { 1 } else { 0 });
    io::print_i32("FAIL_FS: ", f_sz as i32);
    io::print_i32("FAIL_RXP: ", rx_port as i32);
    io::print_i32("FAIL_TXP: ", tx_port as i32);
    io::print_i32("FAIL_SENT: ", sent);
    io::print_i32("FAIL_GOT: ", got);
    io::print_i32("FAIL_PEERP: ", peer_p as i32);
    return 1;
}
"#,
        )
        .unwrap();

        let (_c99, _llvm, run_outs) = compile_and_run_dual(&main_rts, &dir, "t78");
        if let Some((c_out, ll_out)) = run_outs {
            assert_eq!(c_out, ll_out, "C99 and --llvm outputs differ!");
            assert!(
                ll_out.contains("OK_HAL_NET_P0"),
                "Expected OK_HAL_NET_P0, got:\n{}",
                ll_out
            );
        }
    }

    #[test]
    fn test_79_gfx_device_programmable_rhi_compute_zero_readback_and_device_loss() {
        let dir = std::env::temp_dir().join("rtsc_test_79_gfx_rhi");
        let _ = std::fs::remove_dir_all(&dir);
        let gpu_dir = dir.join("engine").join("gpu");
        std::fs::create_dir_all(&gpu_dir).unwrap();
        let _guard = TempDirGuard(dir.clone());

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for f in ["vulkan_defs.rts", "dx12_defs.rts", "vram_arena.rts", "barrier.rts", "rhi.rts"] {
            std::fs::copy(root.join("src/engine/gpu").join(f), gpu_dir.join(f)).unwrap();
        }

        // Verify WGSL lowering for ReadSlice / MutSlice storage buffers and nested @shader_shared structs
        let gpu_shader_src = r#"
module test.gpu_wgsl_slice;
@shader_shared
struct SimParticle {
    pos: vec4,
    vel: vec4,
}
@shader_shared
struct SimBatch {
    head: SimParticle,
    params: vec4,
}
@gpu_kernel
pub fn sim_particles_wgsl(particles: cap MutSlice<SimParticle>, batches: cap ReadSlice<SimBatch>) {
    let n: usize = particles.len();
    for i in 0..n {
        particles[i].pos.x = particles[i].pos.x + batches[0].params.x;
    }
}
"#;
        let (gpu_ast, gpu_rep) = compile_and_check(gpu_shader_src, "gpu_wgsl_slice.rts");
        assert_eq!(gpu_rep.status, "ok", "{}", gpu_rep.to_human_terminal());
        let wgsl = crate::codegen_gpu::GpuCodegen::emit_wgsl(&gpu_ast.unwrap());
        assert!(wgsl.contains("@group(0) @binding(0) var<storage, read_write> particles: array<SimParticle>;"));
        assert!(wgsl.contains("@group(0) @binding(1) var<storage, read> batches: array<SimBatch>;"));

        let main_rts = dir.join("main.rts");
        std::fs::write(
            &main_rts,
            r#"
module test.gfx_device_rhi;

import engine.gpu.vulkan_defs;
import engine.gpu.rhi;

pub fn main(arena: cap StaticArena) -> i32 {
    let mut dev: rhi::RhiDevice = rhi::rhi_device_init(
        rhi::BACKEND_VULKAN,
        0,
        640,
        360,
        16 * 1024 * 1024,
        false
    );

    // 1. 256-byte uniform alignment & PipelineDesc immutable cache
    let al_ok: bool = (rhi::rhi_align_uniform_offset(1) == 256)
        && (rhi::rhi_align_uniform_offset(256) == 256)
        && (rhi::rhi_align_uniform_offset(300) == 512)
        && (rhi::CLIP_DEPTH_ZERO_TO_ONE == 1);

    let pdesc: rhi::PipelineDesc = rhi::rhi_pipeline_desc_default(1, 32);
    let p1: u32 = rhi::rhi_get_or_create_pipeline(inout dev, pdesc);
    let p2: u32 = rhi::rhi_get_or_create_pipeline(inout dev, pdesc);

    // 2. Offscreen G-Buffer MRT FBO + explicit RenderPassDesc clear + async texture readback
    let fbo: u32 = rhi::rhi_create_render_target(
        inout dev,
        4,
        4,
        rhi::TEX_FMT_RGBA8,
        true,
        1,
        true,
        false
    );
    let g_albedo: u32 = rhi::rhi_framebuffer_color_texture(dev, fbo);
    let g_depth: u32 = rhi::rhi_framebuffer_depth_texture(dev, fbo);
    let g_normal: u32 = rhi::rhi_framebuffer_gbuffer_texture(dev, fbo, 0);

    let mut cmd: rhi::RhiCommandList = rhi::rhi_begin_frame(inout dev);
    rhi::rhi_timer_begin_pass(cmd, 0);
    let mut rp: rhi::RenderPassDesc = rhi::rhi_render_pass_desc_default(fbo);
    rp.clear_r = 1.0;
    rp.clear_g = 0.0;
    rp.clear_b = 0.0;
    rp.clear_a = 1.0;
    rhi::rhi_begin_render_pass(cmd, rp);
    rhi::rhi_set_viewport(cmd, 0, 0, 4, 4);
    rhi::rhi_set_scissor(cmd, true, 0, 0, 4, 4);
    rhi::rhi_end_render_pass(cmd);
    rhi::rhi_timer_end_pass(cmd, 0);

    let tex_px: cap MutSlice<u8> = arena.alloc_slice(64);
    let rb_tex: u32 = rhi::rhi_request_texture_readback(inout dev, fbo, 0, 0, 4, 4);
    let tex_ready: bool = rhi::rhi_poll_readback(dev, rb_tex);
    let tex_bytes: u32 = rhi::rhi_take_readback_u8(inout dev, rb_tex, tex_px);

    // 3. Storage | Vertex buffer + Compute simulation (KERNEL_PARTICLES_SIM) + Zero-Readback vertex bind
    let part_in: cap MutSlice<f32> = arena.alloc_slice(8);
    part_in[0] = 1.0;
    part_in[1] = 2.0;
    part_in[2] = 3.0;
    part_in[3] = 1.0;
    part_in[4] = 16.0;
    part_in[5] = 0.0;
    part_in[6] = 0.0;
    part_in[7] = 0.0;
    let pbuf: u32 = rhi::rhi_create_buffer(
        inout dev,
        32,
        rhi::BUFFER_USAGE_STORAGE | rhi::BUFFER_USAGE_VERTEX
    );
    let up_ok: bool = rhi::rhi_update_buffer_f32(inout dev, pbuf, 0, part_in, 8);
    let comp: u32 = rhi::rhi_create_compute_program(inout dev, rhi::KERNEL_PARTICLES_SIM, 64, 1, 1);
    let b0: rhi::GfxComputeBinding = rhi::rhi_compute_binding_storage(pbuf, 0, 32, false);
    let b1: rhi::GfxComputeBinding = rhi::rhi_compute_binding_none();
    let disp_ok: bool = rhi::rhi_dispatch_compute(cmd, comp, b0, b1, 1, 1, 1);

    // Bind directly as vertex buffer without CPU readback
    rhi::rhi_bind_vertex_buffer(cmd, 0, pbuf, 0, 32);

    // Optional async readback to verify particle x advanced by vx * 0.015625 = 1.25
    let part_out: cap MutSlice<f32> = arena.alloc_slice(8);
    let rb_buf: u32 = rhi::rhi_request_buffer_readback(inout dev, pbuf, 0, 32);
    let buf_floats: u32 = rhi::rhi_take_readback_f32(inout dev, rb_buf, part_out);

    let _pres_ok: bool = rhi::rhi_end_frame_and_present(dev, inout cmd);

    // 4. Device Loss & Recovery state machine
    let gen0: u64 = rhi::rhi_device_generation(dev);
    rhi::rhi_simulate_device_lost(inout dev);
    let st_lost: u32 = rhi::rhi_device_state(dev);
    let frame_during_loss: bool = rhi::rhi_begin_device_frame(inout dev);
    let st_rec: u32 = rhi::rhi_device_state(dev);
    let rec_ok: bool = rhi::rhi_recover_device(inout dev);
    let st_live: u32 = rhi::rhi_device_state(dev);
    let gen1: u64 = rhi::rhi_device_generation(dev);

    rhi::rhi_destroy_buffer(inout dev, pbuf);
    rhi::rhi_destroy_framebuffer(inout dev, fbo);

    if al_ok && p1 > 0 && p1 == p2
       && g_albedo > 0 && g_normal > 0 && g_depth > 0
       && tex_ready && tex_bytes == 64 && tex_px[0] == 255
       && up_ok && disp_ok && buf_floats == 8 && part_out[0] > 1.24 && part_out[0] < 1.26
       && st_lost == rhi::DEVICE_STATE_LOST && !frame_during_loss
       && st_rec == rhi::DEVICE_STATE_RECOVERING && rec_ok
       && st_live == rhi::DEVICE_STATE_LIVE && gen1 == gen0 + 1 {
        io::println("OK_GFX_DEVICE_RHI");
        return 0;
    }
    return 1;
}
"#,
        )
        .unwrap();

        let (_c99, _llvm, run_outs) = compile_and_run_dual(&main_rts, &dir, "t79");
        if let Some((c_out, ll_out)) = run_outs {
            let c_clean: String = c_out
                .lines()
                .filter(|l| !l.starts_with("[VULKAN HW] "))
                .map(|l| format!("{}\n", l))
                .collect();
            assert_eq!(c_clean, ll_out, "C99 and --llvm outputs differ!");
            assert!(
                ll_out.contains("OK_GFX_DEVICE_RHI"),
                "Expected OK_GFX_DEVICE_RHI, got:\n{}",
                ll_out
            );
        }
    }

    #[test]
    fn test_80_shadow_atlas_transactional_and_render_graph_dead_pass_culling_pool() {
        let dir = std::env::temp_dir().join("rtsc_test_80_rg_atlas");
        let _ = std::fs::remove_dir_all(&dir);
        let gpu_dir = dir.join("engine").join("gpu");
        std::fs::create_dir_all(&gpu_dir).unwrap();
        let _guard = TempDirGuard(dir.clone());

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for f in [
            "vulkan_defs.rts",
            "dx12_defs.rts",
            "vram_arena.rts",
            "barrier.rts",
            "rhi.rts",
            "shadow_atlas.rts",
            "render_graph.rts",
        ] {
            std::fs::copy(root.join("src/engine/gpu").join(f), gpu_dir.join(f)).unwrap();
        }

        let main_rts = dir.join("main.rts");
        std::fs::write(
            &main_rts,
            r#"
module test.rg_and_shadow_atlas;

import engine.gpu.rhi;
import engine.gpu.shadow_atlas;
import engine.gpu.render_graph;

pub fn main(arena: cap StaticArena) -> i32 {
    // 1. ShadowAtlas transactional all-or-nothing allocator
    let occ_buf: cap MutSlice<u8> = arena.alloc_slice(16);
    let tx_buf: cap MutSlice<u32> = arena.alloc_slice(8);
    let ty_buf: cap MutSlice<u32> = arena.alloc_slice(8);
    let ts_buf: cap MutSlice<u32> = arena.alloc_slice(8);
    let tcells_buf: cap MutSlice<u32> = arena.alloc_slice(8);
    let tcx_buf: cap MutSlice<u32> = arena.alloc_slice(8);
    let tcy_buf: cap MutSlice<u32> = arena.alloc_slice(8);

    let mut atlas: shadow_atlas::ShadowAtlas = shadow_atlas::ShadowAtlas {
        max_size: 1024,
        min_tile_size: 256,
        max_tiles: 8,
        grid_dim: 4,
        tile_count: 0,
        occupied: occ_buf,
        tiles_x: tx_buf,
        tiles_y: ty_buf,
        tiles_size: ts_buf,
        tiles_cells: tcells_buf,
        tiles_cx: tcx_buf,
        tiles_cy: tcy_buf,
    };
    shadow_atlas::shadow_atlas_init(inout atlas, 1024, 256, 8);

    let mut ref0: u32 = 99;
    let b0: i32 = shadow_atlas::shadow_atlas_allocate(inout atlas, 1, 2, inout ref0);
    let mut ref1: u32 = 99;
    let b1: i32 = shadow_atlas::shadow_atlas_allocate(inout atlas, 2, 1, inout ref1);
    let cnt1: u32 = atlas.tile_count;
    let occ1: u32 = shadow_atlas::shadow_atlas_occupied_size(atlas);
    let u0: vec4 = shadow_atlas::shadow_atlas_unit_rect(atlas, 0, occ1);

    // Transactional rollback when a batch fails (TooLarge: 8 cells * 256 = 2048 > 1024)
    let mut ref_big: u32 = 99;
    let b_big: i32 = shadow_atlas::shadow_atlas_allocate(inout atlas, 1, 8, inout ref_big);
    let cnt_after_big: u32 = atlas.tile_count;

    // Transactional rollback on NoSpace (13 of 16 cells triggers rollback of the first allocated 1x1 tiles in the batch)
    let mut ref_nospace: u32 = 99;
    let b_nospace: i32 = shadow_atlas::shadow_atlas_allocate(inout atlas, 4, 2, inout ref_nospace);
    let cnt_after_nospace: u32 = atlas.tile_count;

    let atlas_ok: bool = (b0 == 0 && ref0 == shadow_atlas::REFUSAL_NONE)
        && (b1 == 1 && ref1 == shadow_atlas::REFUSAL_NONE)
        && (cnt1 == 3)
        && (occ1 == 1024)
        && (u0.z > 0.49 && u0.z < 0.51)
        && (b_big == -1 && ref_big == shadow_atlas::REFUSAL_TOO_LARGE)
        && (cnt_after_big == 3)
        && (b_nospace == -1 && ref_nospace == shadow_atlas::REFUSAL_NO_SPACE)
        && (cnt_after_nospace == 3);

    // 2. RenderGraph dead-pass culling + TargetPool transient FBO reuse
    let mut dev: rhi::RhiDevice = rhi::rhi_device_init(
        rhi::BACKEND_VULKAN,
        0,
        1280,
        720,
        8 * 1024 * 1024,
        false
    );

    let rk_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let rw_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let rh_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let rfmt_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let rsmp_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let rflg_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let rfbo_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let rtex_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let rref_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let rfw_b: cap MutSlice<i32> = arena.alloc_slice(16);
    let rlr_b: cap MutSlice<i32> = arena.alloc_slice(16);
    let pr0_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let pr1_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let pr2_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let pr3_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let pd0_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let pd1_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let pw_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let pflg_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let pcul_b: cap MutSlice<u8> = arena.alloc_slice(16);
    let pfbo_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let tfbo_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let tw_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let th_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let tfmt_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let tsmp_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let tflg_b: cap MutSlice<u32> = arena.alloc_slice(16);
    let tuse_b: cap MutSlice<u8> = arena.alloc_slice(16);

    let mut rg: render_graph::RenderGraph = render_graph::RenderGraph {
        base_width: 1280,
        base_height: 720,
        res_count: 0,
        pass_count: 0,
        pool_count: 0,
        pool_reuse_hits: 0,
        res_kind: rk_b,
        res_w: rw_b,
        res_h: rh_b,
        res_fmt: rfmt_b,
        res_samples: rsmp_b,
        res_flags: rflg_b,
        res_phys_fbo: rfbo_b,
        res_phys_tex: rtex_b,
        res_ref_count: rref_b,
        res_first_write: rfw_b,
        res_last_read: rlr_b,
        pass_r0: pr0_b,
        pass_r1: pr1_b,
        pass_r2: pr2_b,
        pass_r3: pr3_b,
        pass_d0: pd0_b,
        pass_d1: pd1_b,
        pass_write: pw_b,
        pass_flags: pflg_b,
        pass_culled: pcul_b,
        pass_phys_fbo: pfbo_b,
        pool_fbo: tfbo_b,
        pool_w: tw_b,
        pool_h: th_b,
        pool_fmt: tfmt_b,
        pool_samples: tsmp_b,
        pool_flags: tflg_b,
        pool_in_use: tuse_b,
    };
    render_graph::rg_begin(inout rg, 1280, 720);

    let td_hdr: render_graph::TargetDesc =
        render_graph::rg_target_desc_scaled(1.0, rhi::TEX_FMT_RGBA16F, true, false);
    let res_t1: u32 = render_graph::rg_create_target(inout rg, td_hdr);
    let res_t2: u32 = render_graph::rg_create_target(inout rg, td_hdr);
    let res_t3: u32 = render_graph::rg_create_target(inout rg, td_hdr);
    let res_dead: u32 = render_graph::rg_create_target(inout rg, td_hdr);
    let res_final: u32 = render_graph::rg_create_external_target(inout rg, td_hdr);

    // Pass 0: writes res_t1
    let p0: render_graph::PassDesc = render_graph::rg_pass_desc_new(res_t1, false, false);
    let idx0: u32 = render_graph::rg_add_pass(inout rg, p0);

    // Pass 1: reads res_t1 (last_read of res_t1 = 1), writes res_t2
    let mut p1: render_graph::PassDesc = render_graph::rg_pass_desc_new(res_t2, false, false);
    p1.read0 = res_t1;
    let idx1: u32 = render_graph::rg_add_pass(inout rg, p1);

    // Pass 2: reads res_t2, writes res_t3 (reuses res_t1's physical FBO from pool!)
    let mut p2: render_graph::PassDesc = render_graph::rg_pass_desc_new(res_t3, false, false);
    p2.read0 = res_t2;
    let idx2: u32 = render_graph::rg_add_pass(inout rg, p2);

    // Pass 3: reads res_t3, writes res_final (external)
    let mut p3: render_graph::PassDesc = render_graph::rg_pass_desc_new(res_final, false, true);
    p3.read0 = res_t3;
    let idx3: u32 = render_graph::rg_add_pass(inout rg, p3);

    // Pass 4: dead pass (writes res_dead which nobody reads and keep == false)
    let p4: render_graph::PassDesc = render_graph::rg_pass_desc_new(res_dead, false, false);
    let idx4: u32 = render_graph::rg_add_pass(inout rg, p4);

    let active_passes: u32 = render_graph::rg_compile(inout rg, inout dev);
    let p0_live: bool = !render_graph::rg_is_pass_culled(rg, idx0);
    let p1_live: bool = !render_graph::rg_is_pass_culled(rg, idx1);
    let p2_live: bool = !render_graph::rg_is_pass_culled(rg, idx2);
    let p3_live: bool = !render_graph::rg_is_pass_culled(rg, idx3);
    let p4_culled: bool = render_graph::rg_is_pass_culled(rg, idx4);
    let reuse_cnt: u32 = render_graph::rg_pool_reuse_count(rg);

    if atlas_ok && active_passes == 4 && p0_live && p1_live && p2_live && p3_live && p4_culled && reuse_cnt >= 1 {
        io::println("OK_RG_AND_ATLAS");
        return 0;
    }
    return 1;
}
"#,
        )
        .unwrap();

        let (_c99, _llvm, run_outs) = compile_and_run_dual(&main_rts, &dir, "t80");
        if let Some((c_out, ll_out)) = run_outs {
            let c_clean: String = c_out
                .lines()
                .filter(|l| !l.starts_with("[VULKAN HW] "))
                .map(|l| format!("{}\n", l))
                .collect();
            assert_eq!(c_clean, ll_out, "C99 and --llvm outputs differ!");
            assert!(
                ll_out.contains("OK_RG_AND_ATLAS"),
                "Expected OK_RG_AND_ATLAS, got:\n{}",
                ll_out
            );
        }
    }

    #[test]
    fn test_81_str_methods_and_llvm_alloca_hoisting() {
        let dir = std::env::temp_dir().join("rtsc_test_81_str_alloca");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = TempDirGuard(dir.clone());

        let toml_path = dir.join("rts.toml");
        std::fs::write(&toml_path, "[memory]\nstatic_arena_mb = 1024\n").unwrap();
        let main_rts = dir.join("main.rts");
        assert_eq!(read_static_arena_mb_from_rts_toml(&main_rts), 1024);

        std::fs::write(&toml_path, "[memory]\nstatic_arena_mb = 2048\n").unwrap();
        assert_eq!(read_static_arena_mb_from_rts_toml(&main_rts), 1024);

        std::fs::write(&toml_path, "[memory]\nstatic_arena_mb = 16\n").unwrap();
        std::fs::write(
            &main_rts,
            r#"
module test.str_and_hoist;

fn eval_guard(s: str, idx: usize) -> u32 {
    if idx < s.len() && (s.byte_at(idx) == 90 || s.byte_at(idx) == 80) {
        return 1;
    }
    return 0;
}

pub fn main(arena: cap StaticArena) -> i32 {
    let scratch: cap MutSlice<u32> = arena.alloc_slice(4);
    scratch[0] = 1;
    let tag: str = "ZP-v2.3";
    let slen: usize = tag.len();
    let b0: u8 = tag.byte_at(0);
    let b1: u8 = tag.byte_at(1);
    let boob: u8 = tag.byte_at(99);

    let mut acc: u32 = 0;
    let mut i: u32 = 0;
    while i < 200000 {
        let idx: usize = (i % 7) as usize;
        let pick: u32 = if (i & 1) == 0 && idx < 4 {
            eval_guard(tag, idx)
        } else {
            0
        };
        acc += pick;
        i += 1;
    }

    if slen == 7 && b0 == 90 && b1 == 80 && boob == 0 && acc > 20000 && scratch[0] == 1 {
        io::println("OK_STR_HOIST");
        return 0;
    }
    return 1;
}
"#,
        )
        .unwrap();

        let (c99, llvm, run_outs) = compile_and_run_dual(&main_rts, &dir, "t81");
        assert!(c99.contains("rts_str_len") && c99.contains("rts_str_byte_at"));

        // Verify zero `alloca` outside `entry:` in user functions (`define dso_local`)
        let mut in_user_fn = false;
        let mut in_entry = false;
        for line in llvm.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("define dso_local ") {
                in_user_fn = true;
                in_entry = false;
            } else if in_user_fn && trimmed == "}" {
                in_user_fn = false;
                in_entry = false;
            } else if in_user_fn && trimmed == "entry:" {
                in_entry = true;
            } else if in_user_fn && trimmed.ends_with(':') && !trimmed.starts_with(';') {
                in_entry = false;
            } else if in_user_fn && trimmed.contains("= alloca ") {
                assert!(
                    in_entry,
                    "Found non-entry-block alloca in LLVM IR user function: {}",
                    trimmed
                );
            }
        }

        if let Some((c_out, ll_out)) = run_outs {
            assert_eq!(c_out, ll_out, "C99 and --llvm outputs differ!");
            assert!(
                ll_out.contains("OK_STR_HOIST"),
                "Expected OK_STR_HOIST, got:\n{}",
                ll_out
            );
        }
    }

    #[test]
    fn test_82_vulkan_rhi_v232_hud_textures_clear_shadow_custom_spirv() {
        let dir = std::env::temp_dir().join("rtsc_test_82_vk_rhi");
        let _ = std::fs::remove_dir_all(&dir);
        let gpu_dir = dir.join("engine").join("gpu");
        std::fs::create_dir_all(&gpu_dir).unwrap();
        let _guard = TempDirGuard(dir.clone());

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for f in [
            "vulkan_defs.rts",
            "dx12_defs.rts",
            "vram_arena.rts",
            "barrier.rts",
            "rhi.rts",
        ] {
            std::fs::copy(root.join("src/engine/gpu").join(f), gpu_dir.join(f)).unwrap();
        }

        let main_rts = dir.join("main.rts");
        std::fs::write(
            &main_rts,
            r#"
module test.rhi_v232;

import engine.gpu.rhi;
import engine.gpu.vulkan_defs;

pub fn main(arena: cap StaticArena) -> i32 {
    let mut dev: rhi::RhiDevice = rhi::rhi_device_init(
        rhi::BACKEND_VULKAN,
        0,
        1280,
        720,
        64 * 1024 * 1024,
        false
    );
    if !dev.is_valid {
        return 1;
    }

    rhi::rhi_set_clear_color(dev, 0.02, 0.04, 0.06, 1.0);
    rhi::rhi_set_postprocess_params(dev, 1.15, 0.35, 0.25);
    rhi::rhi_set_msaa_samples(dev, 4);

    let px: cap MutSlice<u8> = arena.alloc_slice(16);
    px.fill(255);
    let px_ptr: u64 = mem::slice_ptr(px);
    let tex_h: u64 = vulkan_defs::rtsc_vk_create_texture_rgba_ptr(dev.native_device_h, 2, 2, px_ptr);
    if tex_h == 0 {
        return 2;
    }

    let mut cmd: rhi::RhiCommandList = rhi::rhi_begin_frame(inout dev);
    rhi::rhi_begin_shadow_pass(cmd, 1, 0);
    rhi::rhi_end_shadow_pass(cmd);
    rhi::rhi_draw_rect_2d(cmd, 16.0, 16.0, 220.0, 48.0, 0xCC102030);
    rhi::rhi_draw_text_2d(cmd, 24.0, 28.0, 2.0, 0xFFFFFFFF, "HP 100");
    let presented: bool = rhi::rhi_end_frame_and_present(dev, inout cmd);

    rhi::rhi_texture_destroy(dev, tex_h);
    let tex_h2: u64 = vulkan_defs::rtsc_vk_create_texture_rgba_ptr(dev.native_device_h, 2, 2, px_ptr);

    if presented && tex_h2 >= 1 {
        io::println("OK_RHI_V232");
        return 0;
    }
    return 3;
}
"#,
        )
        .unwrap();

        let (c99, _llvm, run_outs) = compile_and_run_dual(&main_rts, &dir, "t82");
        assert!(c99.contains("textures[256]"), "Expected 256 texture pool in C99");
        assert!(
            c99.contains("rtsc_vk_destroy_texture") && c99.contains("rtsc_vk_cmd_draw_text_2d"),
            "Expected RHI destroy/HUD helpers in C99"
        );
        // Check custom SPIR-V pipe_h >= 100ull block binds descriptor sets (`fn_bdesc`)
        let custom_pos = c99.find("pass.pipe_h >= 100ull").expect("custom pipe block");
        let custom_slice = &c99[custom_pos..custom_pos + 700];
        assert!(
            custom_slice.contains("fn_bdesc"),
            "Custom SPIR-V pipeline must call fn_bdesc!"
        );

        if let Some((c_out, ll_out)) = run_outs {
            let c_clean: String = c_out
                .lines()
                .filter(|l| !l.starts_with("[VULKAN HW] "))
                .map(|l| format!("{}\n", l))
                .collect();
            assert_eq!(c_clean, ll_out, "C99 and --llvm outputs differ!");
            assert!(
                ll_out.contains("OK_RHI_V232"),
                "Expected OK_RHI_V232, got:\n{}",
                ll_out
            );
        }
    }

    #[test]
    fn test_83_raw_mouse_gamepad_triggers_and_audio_streaming() {
        let dir = std::env::temp_dir().join("rtsc_test_83_hal_stream");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = TempDirGuard(dir.clone());

        let wav_path = dir.join("stream_test.wav").to_string_lossy().replace('\\', "/");
        let main_rts = dir.join("main.rts");
        let src = format!(
            r#"
module test.hal_stream;

pub fn main(
    arena: cap StaticArena,
    win: cap WindowHost,
    inp: cap InputDevice,
    aud: cap AudioDevice
) -> i32 {{
    let opened: bool = win.open_headless(640, 360, 2);
    win.set_raw_mouse_input(true);
    inp.poll();
    let rdx: i32 = inp.raw_mouse_dx();
    let rdy: i32 = inp.raw_mouse_dy();
    let glt: f32 = inp.gamepad_left_trigger();
    let grt: f32 = inp.gamepad_right_trigger();

    let _init_ok: bool = aud.mixer_init(44100);
    let wav_ok: bool = aud.write_synth_wav("{wav}", 44100, 4410, 2);
    let sid: i32 = aud.mixer_stream_open("{wav}", true);
    let pcm_buf: cap MutSlice<i16> = arena.alloc_slice(512);
    let got: usize = aud.mixer_stream_update(sid, pcm_buf);
    let mut nz: i32 = 0;
    let mut i: usize = 0;
    while i < got {{
        if pcm_buf[i] != 0 {{
            nz += 1;
        }}
        i += 1;
    }}
    aud.mixer_stream_close(sid);
    win.close();

    if opened && wav_ok && sid >= 0 && got == 512 && nz > 10 && rdx >= -100000 && rdy >= -100000 && glt >= 0.0 && grt >= 0.0 {{
        io::println("OK_HAL_STREAM");
        return 0;
    }}
    return 1;
}}
"#,
            wav = wav_path
        );
        std::fs::write(&main_rts, src).unwrap();

        let (_c99, _llvm, run_outs) = compile_and_run_dual(&main_rts, &dir, "t83");
        if let Some((c_out, ll_out)) = run_outs {
            assert_eq!(c_out, ll_out, "C99 and --llvm outputs differ!");
            assert!(
                ll_out.contains("OK_HAL_STREAM"),
                "Expected OK_HAL_STREAM, got:\n{}",
                ll_out
            );
        }
    }

    #[test]
    fn test_84_pure_rts_bvh_navmesh3d_coroutine_imgui_toml() {
        let dir = std::env::temp_dir().join("rtsc_test_84_pure_rts");
        let _ = std::fs::remove_dir_all(&dir);
        let core_dir = dir.join("engine").join("core");
        let math_dir = dir.join("engine").join("math");
        let phys_dir = dir.join("engine").join("physics");
        let ai_dir = dir.join("engine").join("ai");
        let ui_dir = dir.join("engine").join("ui");
        let tools_dir = dir.join("tools");
        std::fs::create_dir_all(&core_dir).unwrap();
        std::fs::create_dir_all(&math_dir).unwrap();
        std::fs::create_dir_all(&phys_dir).unwrap();
        std::fs::create_dir_all(&ai_dir).unwrap();
        std::fs::create_dir_all(&ui_dir).unwrap();
        std::fs::create_dir_all(&tools_dir).unwrap();
        let _guard = TempDirGuard(dir.clone());

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        std::fs::copy(root.join("src/engine/core/coroutine.rts"), core_dir.join("coroutine.rts")).unwrap();
        for f in ["vec2.rts", "vec3.rts", "vec4.rts", "quat.rts"] {
            std::fs::copy(root.join("src/engine/math").join(f), math_dir.join(f)).unwrap();
        }
        std::fs::copy(root.join("src/engine/physics/bvh.rts"), phys_dir.join("bvh.rts")).unwrap();
        std::fs::copy(root.join("src/engine/ai/navmesh_3d.rts"), ai_dir.join("navmesh_3d.rts")).unwrap();
        std::fs::copy(root.join("src/engine/ui/imgui_rts.rts"), ui_dir.join("imgui_rts.rts")).unwrap();
        std::fs::copy(root.join("src/tools/toml_loader.rts"), tools_dir.join("toml_loader.rts")).unwrap();

        let main_rts = dir.join("main.rts");
        std::fs::write(
            &main_rts,
            r#"
module test.pure_rts_modules;

import engine.core.coroutine;
import engine.math.vec3;
import engine.physics.bvh;
import engine.ai.navmesh_3d;
import engine.ui.imgui_rts;
import tools.toml_loader;

pub fn main(arena: cap StaticArena) -> i32 {
    // 1. Coroutine StepMachine
    let mut sm: coroutine::StepMachine = coroutine::step_init(0);
    coroutine::step_begin(inout sm, 1);
    let w0: bool = coroutine::step_wait(inout sm, 0.25, 0.5);
    let w1: bool = coroutine::step_wait(inout sm, 0.30, 0.5);
    coroutine::step_goto(inout sm, 2);
    coroutine::step_finish(inout sm);
    let sm_ok: bool = (!w0) && w1 && coroutine::step_is_done(sm);

    // 2. BVH Raycast & Capsule Sweep
    let tris: cap MutSlice<bvh::BvhTri> = arena.alloc_slice(4);
    let nodes: cap MutSlice<bvh::BvhNode> = arena.alloc_slice(8);
    tris[0] = bvh::BvhTri {
        v0: vec3::vec3_new(-4.0, 0.0, -4.0),
        v1: vec3::vec3_new(4.0, 0.0, -4.0),
        v2: vec3::vec3_new(0.0, 0.0, 4.0),
        normal: vec3::vec3_new(0.0, 1.0, 0.0),
        user_id: 77,
    };
    let ncnt: u32 = bvh::bvh_build(tris, 1, nodes, 2);
    let rhit: bvh::BvhHit = bvh::bvh_raycast(nodes, ncnt, tris, vec3::vec3_new(0.0, 3.0, 0.0), vec3::vec3_new(0.0, -1.0, 0.0), 10.0);
    let chit: bvh::CapsuleSweepHit = bvh::bvh_capsule_sweep(nodes, ncnt, tris, vec3::vec3_new(0.0, 0.2, 0.0), vec3::vec3_new(0.0, 1.6, 0.0), 0.4);
    let bvh_ok: bool = rhit.hit && rhit.user_id == 77 && (rhit.distance > 2.9 && rhit.distance < 3.1) && chit.hit && chit.grounded;

    // 3. Multi-floor NavMesh3D with OffMeshLink ramp
    let nav_nodes: cap MutSlice<navmesh_3d::NavNode3D> = arena.alloc_slice(8);
    let nav_links: cap MutSlice<navmesh_3d::OffMeshLink> = arena.alloc_slice(4);
    let ef: cap MutSlice<u32> = arena.alloc_slice(16);
    let et: cap MutSlice<u32> = arena.alloc_slice(16);
    let ec: cap MutSlice<f32> = arena.alloc_slice(16);
    let mut nav: navmesh_3d::NavMesh3D = navmesh_3d::nav3d_init(8, 16, 4);
    let n0: i32 = navmesh_3d::nav3d_add_node(inout nav, nav_nodes, vec3::vec3_new(0.0, 0.0, 0.0), 0, 1.0);
    let n1: i32 = navmesh_3d::nav3d_add_node(inout nav, nav_nodes, vec3::vec3_new(4.0, 0.0, 0.0), 0, 1.0);
    let n2: i32 = navmesh_3d::nav3d_add_node(inout nav, nav_nodes, vec3::vec3_new(8.0, 4.0, 0.0), 1, 1.0);
    let n3: i32 = navmesh_3d::nav3d_add_node(inout nav, nav_nodes, vec3::vec3_new(12.0, 4.0, 0.0), 1, 1.0);
    let _c0: bool = navmesh_3d::nav3d_connect(inout nav, ef, et, ec, n0 as u32, n1 as u32, 4.0, true);
    let _l0: bool = navmesh_3d::nav3d_add_offmesh_link(inout nav, nav_links, ef, et, ec, n1 as u32, n2 as u32, navmesh_3d::LINK_RAMP, 5.6, true);
    let _c1: bool = navmesh_3d::nav3d_connect(inout nav, ef, et, ec, n2 as u32, n3 as u32, 4.0, true);

    let g_sc: cap MutSlice<f32> = arena.alloc_slice(8);
    let f_sc: cap MutSlice<f32> = arena.alloc_slice(8);
    let cf_sc: cap MutSlice<i32> = arena.alloc_slice(8);
    let cl_sc: cap MutSlice<u8> = arena.alloc_slice(8);
    let op_sc: cap MutSlice<u8> = arena.alloc_slice(8);
    let path_out: cap MutSlice<u32> = arena.alloc_slice(8);
    let plen: u32 = navmesh_3d::nav3d_find_path(nav, nav_nodes, ef, et, ec, 0, 3, g_sc, f_sc, cf_sc, cl_sc, op_sc, path_out);
    let nav_ok: bool = (plen == 4) && (path_out[0] == 0) && (path_out[1] == 1) && (path_out[2] == 2) && (path_out[3] == 3);

    // 4. ImGui TextInput + Dropdown
    let ui_v: cap MutSlice<imgui_rts::UiVertex> = arena.alloc_slice(256);
    let ui_i: cap MutSlice<u32> = arena.alloc_slice(512);
    let t_chars: cap MutSlice<u8> = arena.alloc_slice(32);
    let mut t_len: u32 = 0;
    let mut sel: u32 = 0;
    let mut uctx: imgui_rts::UiContext = imgui_rts::ui_init(1280.0, 720.0, true, 256, 512);
    imgui_rts::ui_begin_frame(inout uctx, 40.0, 24.0, true);
    let tc0: bool = imgui_rts::ui_text_input(inout uctx, ui_v, ui_i, 10, 200.0, 24.0, "NAME", t_chars, inout t_len, 65, false);
    imgui_rts::ui_end_frame(inout uctx);
    imgui_rts::ui_begin_frame(inout uctx, 40.0, 24.0, false);
    imgui_rts::ui_end_frame(inout uctx);

    uctx.cursor_y = 16.0;
    imgui_rts::ui_begin_frame(inout uctx, 40.0, 24.0, true);
    let _dd0: bool = imgui_rts::ui_dropdown(inout uctx, ui_v, ui_i, 11, 200.0, 24.0, "MODE", inout sel, 3);
    imgui_rts::ui_end_frame(inout uctx);
    uctx.cursor_y = 16.0;
    imgui_rts::ui_begin_frame(inout uctx, 40.0, 24.0, false);
    let dd1: bool = imgui_rts::ui_dropdown(inout uctx, ui_v, ui_i, 11, 200.0, 24.0, "MODE", inout sel, 3);
    imgui_rts::ui_end_frame(inout uctx);
    let ui_ok: bool = tc0 && t_len == 1 && t_chars[0] == 65 && dd1 && sel == 1;

    // 5. TOML Declarative Config Loader
    let toml_raw: str = "[world]\nseed = 42\ngravity = 9.81\ndebug = true\n";
    let tbytes: cap MutSlice<u8> = arena.alloc_slice(128);
    let tlen: usize = toml_raw.len();
    let mut ti: usize = 0;
    while ti < tlen {
        tbytes[ti] = toml_raw.byte_at(ti);
        ti += 1;
    }
    let sec_cnt: u32 = toml_loader::toml_count_sections(tbytes, tlen);
    let t_seed: i32 = toml_loader::toml_parse_i32(tbytes, tlen, "seed", 0);
    let t_grav: f32 = toml_loader::toml_parse_f32(tbytes, tlen, "gravity", 0.0);
    let t_dbg: bool = toml_loader::toml_parse_bool(tbytes, tlen, "debug", false);
    let toml_ok: bool = sec_cnt == 1 && t_seed == 42 && (t_grav > 9.80 && t_grav < 9.82) && t_dbg;

    if sm_ok && bvh_ok && nav_ok && ui_ok && toml_ok {
        io::println("OK_PURE_RTS_MODULES");
        return 0;
    }
    return 1;
}
"#,
        )
        .unwrap();

        let (_c99, _llvm, run_outs) = compile_and_run_dual(&main_rts, &dir, "t84");
        if let Some((c_out, ll_out)) = run_outs {
            assert_eq!(c_out, ll_out, "C99 and --llvm outputs differ!");
            assert!(
                ll_out.contains("OK_PURE_RTS_MODULES"),
                "Expected OK_PURE_RTS_MODULES, got:\n{}",
                ll_out
            );
        }
    }

    #[test]
    fn test_85_baremetal_kernel_main_x86_64_llvm_ir_and_obj() {
        let kernel_src = r#"
module rts_core.boot.kernel_main;

pub const COM1_BASE: u16        = 0x03F8;
pub const LAPIC_MMIO_BASE: u64  = 0xFEE00000;
pub const LAPIC_EOI_OFFSET: u32 = 0x00B0;
pub const IRQ_TIMER_VEC: u8     = 0x20;
pub const EXC_PAGE_FAULT: u8    = 0x0E;

@repr_c
pub struct BootInfo {
    pub magic: u64,
    pub hhdm_offset: u64,
    pub fb_width: u32,
    pub fb_height: u32,
    pub fb_pitch: u32,
    pub fb_bpp: u32,
    pub mem_map_entries: u32,
    pub acpi_rsdp_phys: u64,
}

@repr_c
pub struct InterruptFrame {
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

@component
pub struct KernelTickState {
    pub tick_count: u64,
    pub last_fault_cr2: u64,
    pub active_pid: u32,
    pub preempt_pending: bool,
}

@sealed_sig
fn uart_init(com1: cap PortIO<0x3F8>) {
    com1.out_u8(1, 0x00);
    com1.out_u8(3, 0x80);
    com1.out_u8(0, 0x03);
    com1.out_u8(1, 0x00);
    com1.out_u8(3, 0x03);
    com1.out_u8(2, 0xC7);
    com1.out_u8(4, 0x0B);
}

@sealed_sig
fn uart_write_str(com1: cap PortIO<0x3F8>, msg: str) {
    let n: usize = msg.len();
    let mut i: usize = 0;
    while i < n {
        while (com1.in_u8(5) & 0x20) == 0 {}
        com1.out_u8(0, msg.byte_at(i));
        i += 1;
    }
}

@sealed_sig
fn fb_clear_and_banner(
    fb: cap Framebuffer,
    width: u32,
    height: u32,
    bg_argb: u32,
    accent_argb: u32
) {
    fb.fill_rect(0, 0, width, height, bg_argb);
    fb.fill_rect(0, 0, width, 28, accent_argb);
}

@interrupt_handler(vector = 0x20)
@sealed_sig
pub fn irq_timer_handler(
    frame: InterruptFrame,
    _irq: cap Interrupt<0x20>,
    lapic: cap MmioRegion<0xFEE00000>,
    state: cap MutColumn<KernelTickState>
) {
    let _rip: u64 = frame.rip;
    state[0].tick_count += 1;
    state[0].preempt_pending = true;
    lapic.write_u32_volatile(LAPIC_EOI_OFFSET, 0);
}

@interrupt_handler(vector = 0x0E)
@sealed_sig
pub fn exc_page_fault_handler(
    frame: InterruptFrame,
    error_code: u64,
    cpu: cap CpuControl,
    com1: cap PortIO<0x3F8>,
    state: cap MutColumn<KernelTickState>
) {
    let fault_addr: u64 = cpu.read_cr2();
    state[0].last_fault_cr2 = fault_addr;

    let mut line: str128 = str128::new();
    line.push_str("[rts-core] PAGE FAULT rip=");
    line.push_u64(frame.rip);
    line.push_str(" err=");
    line.push_u64(error_code);
    line.push_str("\n");
    uart_write_str(com1, line.as_str());

    cpu.cli();
    while true {
        cpu.hlt();
    }
}

@panic_handler
@sealed_sig
pub fn rts_panic_handler(
    code: u32,
    cpu: cap CpuControl,
    com1: cap PortIO<0x3F8>
) {
    let mut msg: str64 = str64::new();
    msg.push_str("[rts-core] KERNEL PANIC code=");
    msg.push_u32(code);
    msg.push_str("\n");
    uart_write_str(com1, msg.as_str());

    cpu.cli();
    while true {
        cpu.hlt();
    }
}

@kernel_entry
@link_section(".text.boot")
@sealed_sig
pub fn kernel_main(
    boot: BootInfo,
    kernel_arena: cap StaticArena,
    cpu: cap CpuControl,
    idt: cap InterruptTable,
    mmu: cap PageTableRoot,
    com1: cap PortIO<0x3F8>,
    lapic: cap MmioRegion<0xFEE00000>,
    fb: cap Framebuffer
) {
    cpu.cli();
    uart_init(com1);
    uart_write_str(com1, "[rts-core] boot v0.1.0-rts (x86_64 freestanding)\n");

    let tick_col: cap MutColumn<KernelTickState> = kernel_arena.alloc_column(1);
    tick_col[0] = KernelTickState {
        tick_count: 0,
        last_fault_cr2: 0,
        active_pid: 0,
        preempt_pending: false,
    };

    fb_clear_and_banner(fb, boot.fb_width, boot.fb_height, 0xFF0E141B, 0xFF1F6FEB);

    idt.register_handler(IRQ_TIMER_VEC, irq_timer_handler);
    idt.register_handler(EXC_PAGE_FAULT, exc_page_fault_handler);
    idt.load(cpu);

    let _pml4_phys: u64 = mmu.current_root_phys();
    let _lapic_id: u32 = lapic.read_u32_volatile(0x0020);
    uart_write_str(com1, "[rts-core] IDT/APIC prontos. Entrando no idle loop.\n");
    cpu.sti();

    while true {
        cpu.hlt();
    }
}
"#;
        let (mod_opt, report) = compile_and_check_baremetal(kernel_src, "kernel_main.rts");
        assert_eq!(report.status, "ok", "Bare-metal kernel_main failed sema:\n{}", report.to_human_terminal());
        let module = mod_opt.unwrap();

        let ll = crate::codegen_llvm::LlvmIrCodegen::emit_baremetal_llvm_ir(
            &module,
            crate::codegen_llvm::BaremetalArch::X86_64,
            16,
        );
        assert!(ll.contains("target triple = \"x86_64-unknown-none-elf\""));
        assert!(!ll.contains("declare i32 @printf"), "Bare-metal IR must not depend on libc @printf");
        assert!(!ll.contains("declare ptr @calloc"), "Bare-metal IR must not depend on libc @calloc");
        assert!(!ll.contains("declare i64 @strlen"), "Bare-metal IR must not depend on libc @strlen");
        assert!(!ll.contains("declare i32 @snprintf"), "Bare-metal IR must not depend on libc @snprintf");
        assert!(ll.contains("define dso_local void @kernel_main("));
        assert!(ll.contains("section \".text.boot\""));
        assert!(ll.contains("define dso_local void @rts_panic_handler("));
        assert!(ll.contains("define x86_intrcc void @__rts_isr_"));
        assert!(ll.contains("outb $0, $1") && ll.contains("inb $1, $0"));
        assert!(ll.contains("load volatile i32") && ll.contains("store volatile i32"));
        assert!(ll.contains("asm sideeffect \"cli\"") && ll.contains("asm sideeffect \"sti\"") && ll.contains("asm sideeffect \"hlt\""));
        assert!(ll.contains("mov %cr2, $0") && ll.contains("mov %cr3, $0"));
        assert!(ll.contains("noredzone"));
        assert!(ll.contains("\"target-features\"=\"-mmx,-sse,-sse2"));
        assert!(ll.contains("!\"Code Model\", i32 4"));
        assert!(ll.contains("!\"llvm.loop.vectorize.enable\", i1 false"));
        assert!(ll.contains("@limine_base_revision"));
        assert!(ll.contains("section \".requests\""));
        assert!(ll.contains("define dso_local void @_start()"));
        assert!(ll.contains("define dso_local ptr @memcpy("));
        assert!(ll.contains("@__rts_gdt64"));
        assert!(ll.contains("@__rts_idt_table"));
        assert!(ll.contains("lgdt"));
        assert!(ll.contains("lidt"));
        assert!(ll.contains("@__rts_boot_memmap"));

        // Compila o LLVM IR freestanding com Clang em objeto ELF64 real se Clang estiver disponível
        let clang_candidates = [
            "clang",
            r"C:\Program Files\LLVM\bin\clang.exe",
            r"C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\Llvm\x64\bin\clang.exe",
            r"C:\Program Files\Microsoft Visual Studio\18\Community\VC\Tools\Llvm\x64\bin\clang.exe",
        ];
        if let Some(clang) = clang_candidates.iter().find(|c| {
            std::process::Command::new(c).arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
        }) {
            let dir = std::env::temp_dir().join("rtsc_test_85_baremetal_obj");
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let _guard = TempDirGuard(dir.clone());
            let ll_path = dir.join("kernel_main.ll");
            let obj_path = dir.join("kernel_main.o");
            std::fs::write(&ll_path, &ll).unwrap();
            let out = std::process::Command::new(clang)
                .args([
                    "-x",
                    "ir",
                    "-target",
                    "x86_64-unknown-none-elf",
                    "-ffreestanding",
                    "-fno-builtin",
                    "-mno-red-zone",
                    "-mcmodel=kernel",
                    "-mno-mmx",
                    "-mno-sse",
                    "-mno-sse2",
                    "-O2",
                    "-Wno-override-module",
                    "-c",
                ])
                .arg(&ll_path)
                .arg("-o")
                .arg(&obj_path)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "[t85] clang baremetal failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let obj_bytes = std::fs::read(&obj_path).unwrap();
            assert!(obj_bytes.len() > 64 && &obj_bytes[0..4] == b"\x7fELF", "Expected ELF64 object file");

            let clang_path = std::path::Path::new(clang);
            let objdump_candidate = clang_path
                .parent()
                .map(|p| p.join("llvm-objdump.exe"))
                .filter(|p| p.is_file())
                .unwrap_or_else(|| std::path::PathBuf::from("llvm-objdump"));
            if let Ok(dis) = std::process::Command::new(&objdump_candidate)
                .arg("-d")
                .arg(&obj_path)
                .output()
            {
                if dis.status.success() {
                    let asm = String::from_utf8_lossy(&dis.stdout);
                    assert!(
                        !asm.to_ascii_lowercase().contains("xmm"),
                        "[t85] Bare-metal x86_64 object must contain zero SSE/XMM instructions!\n{}",
                        asm
                    );
                }
            }
        }
    }

    #[test]
    fn test_86_baremetal_aarch64_and_gbnf_grammar() {
        let src = r#"
module rts_core.arm64_boot;

@repr_c
pub struct BootInfo { pub magic: u64 }

@interrupt_handler(0x20)
@sealed_sig
pub fn arm_irq_tick(frame: BootInfo) {
    let _m: u64 = frame.magic;
}

@kernel_entry
@align(4096)
@sealed_sig
pub fn kernel_main(
    cpu: cap CpuControl,
    idt: cap InterruptTable,
    mmu: cap PageTableRoot,
    uart: cap MmioRegion<0x09000000>
) {
    cpu.cli();
    uart.write_u8_volatile(0, 65);
    let _ttbr: u64 = mmu.current_root_phys();
    idt.register_handler(0x20, arm_irq_tick);
    idt.load(cpu);
    cpu.sti();
    cpu.hlt();
}
"#;
        let (mod_opt, report) = compile_and_check_baremetal(src, "arm64_boot.rts");
        assert_eq!(report.status, "ok", "{}", report.to_human_terminal());
        let ll = crate::codegen_llvm::LlvmIrCodegen::emit_baremetal_llvm_ir(
            &mod_opt.unwrap(),
            crate::codegen_llvm::BaremetalArch::Aarch64,
            8,
        );
        assert!(ll.contains("target triple = \"aarch64-unknown-none-elf\""));
        assert!(ll.contains("msr daifset, #15") && ll.contains("msr daifclr, #15"));
        assert!(ll.contains("asm sideeffect \"wfi\""));
        assert!(ll.contains("mrs $0, ttbr0_el1"));
        assert!(ll.contains("align 4096"));

        let gbnf = gbnf_exporter::export_rustts_gbnf();
        for tok in [
            "@kernel_entry",
            "@link_section",
            "@interrupt_handler",
            "@panic_handler",
            "@align",
            "PortIO",
            "MmioRegion",
            "CpuControl",
            "InterruptTable",
            "PageTableRoot",
            "Framebuffer",
        ] {
            assert!(gbnf.contains(tok), "GBNF grammar missing '{}'", tok);
        }
    }

    #[test]
    fn test_87_baremetal_sema_guards_rts_e0801_to_e0804() {
        // RTS-E0801: hosted OS capability and io::println forbidden in bare-metal
        let bad_host = r#"
module bad.host;
@kernel_entry
@sealed_sig
pub fn kernel_main(fs: cap FileSystem) {
    let _ok: bool = fs.exists("boot.cfg");
    io::println("forbidden");
}
"#;
        let (_, r1) = compile_and_check_baremetal(bad_host, "bad_host.rts");
        assert_eq!(r1.status, "error");
        let e801 = r1.diagnostics.iter().filter(|d| d.error_code == "RTS-E0801").count();
        assert!(e801 >= 2, "Expected >=2 RTS-E0801 errors, got:\n{}", r1.to_human_terminal());

        // RTS-E0802: @interrupt_handler returning non-void or called directly
        let bad_isr = r#"
module bad.isr;
@repr_c
pub struct Frame { pub rip: u64 }
@interrupt_handler(0x20)
@open_sig
pub fn bad_tick(f: Frame) -> i32 {
    return (f.rip as i32);
}
@kernel_entry
@sealed_sig
pub fn kernel_main(idt: cap InterruptTable, f: Frame) {
    let _x: i32 = bad_tick(f);
    idt.register_handler(0x20, kernel_main);
}
"#;
        let (_, r2) = compile_and_check_baremetal(bad_isr, "bad_isr.rts");
        assert_eq!(r2.status, "error");
        let e802 = r2.diagnostics.iter().filter(|d| d.error_code == "RTS-E0802").count();
        assert!(e802 >= 3, "Expected >=3 RTS-E0802 errors, got:\n{}", r2.to_human_terminal());

        // RTS-E0803: PortIO/MmioRegion missing explicit hardware hex address
        let bad_addr = r#"
module bad.addr;
@kernel_entry
@sealed_sig
pub fn kernel_main(p: cap PortIO, m: cap MmioRegion) {
    p.out_u8(0, 1);
    m.write_u32_volatile(0, 1);
}
"#;
        let (_, r3) = compile_and_check_baremetal(bad_addr, "bad_addr.rts");
        assert_eq!(r3.status, "error");
        let e803 = r3.diagnostics.iter().filter(|d| d.error_code == "RTS-E0803").count();
        assert!(e803 >= 2, "Expected >=2 RTS-E0803 errors, got:\n{}", r3.to_human_terminal());

        // RTS-E0804: @kernel_entry with @open_sig or privileged CPU op without cap CpuControl
        let bad_priv = r#"
module bad.priv_op;
struct FakeCpu { id: u32 }
@kernel_entry
@open_sig
pub fn kernel_main(idt: cap InterruptTable, fake: FakeCpu) {
    fake.cli();
    idt.load(idt);
}
"#;
        let (_, r4) = compile_and_check_baremetal(bad_priv, "bad_priv.rts");
        assert_eq!(r4.status, "error");
        let e804 = r4.diagnostics.iter().filter(|d| d.error_code == "RTS-E0804").count();
        assert!(e804 >= 3, "Expected >=3 RTS-E0804 errors, got:\n{}", r4.to_human_terminal());
    }

    #[test]
    fn test_88_baremetal_vmm_and_msr_primitives() {
        let src = r#"
module baremetal.vmm_test;

@repr_c
pub struct BootInfo {
    pub magic: u64,
    pub hhdm_offset: u64,
    pub fb_width: u32,
    pub fb_height: u32,
    pub fb_pitch: u32,
    pub fb_bpp: u32,
    pub mem_map_entries: u32,
    pub acpi_rsdp_phys: u64,
}

@kernel_entry
@link_section(".text.boot")
@sealed_sig
pub fn kernel_main(
    boot: BootInfo,
    cpu: cap CpuControl,
    mmu: cap PageTableRoot
) {
    let efer: u64 = cpu.read_msr(0xC0000080);
    if (efer & ((1 as u64) << 11)) == 0 {
        cpu.write_msr(0xC0000080, efer | ((1 as u64) << 11));
    }

    let pml4_phys: u64 = mmu.read_cr3();
    let frame: u64 = 0x00200000;
    mmu.zero_phys_page(boot.hhdm_offset, frame);
    let pte: u64 = frame | 3 | ((1 as u64) << 63);
    mmu.write_phys_u64(boot.hhdm_offset, pml4_phys, pte);
    let entry: u64 = mmu.read_phys_u64(boot.hhdm_offset, pml4_phys);
    let pfn: u64 = entry >> 12;

    let virt: u64 = 0xFFFFFFFF90000000;
    mmu.invlpg(virt);
    mmu.write_virt_u64(virt, pfn ^ 0xCAFEBABE12345678);
    let readback: u64 = mmu.read_virt_u64(virt);
    if readback == 0 {
        cpu.hlt();
    }
    while true {
        cpu.hlt();
    }
}
"#;
        let (ast_opt, rep) = compile_and_check_baremetal(src, "vmm_test.rts");
        assert_eq!(rep.status, "ok", "[t88] sema failed:\n{}", rep.to_human_terminal());
        let ast = ast_opt.expect("checked ast");
        let ll = codegen_llvm::LlvmIrCodegen::emit_baremetal_llvm_ir(
            &ast,
            codegen_llvm::BaremetalArch::X86_64,
            4,
        );

        assert!(ll.contains("asm sideeffect \"rdmsr\""));
        assert!(ll.contains("asm sideeffect \"wrmsr\""));
        assert!(ll.contains("mov %cr3, $0"));
        assert!(ll.contains("invlpg ($0)"));
        assert!(ll.contains("@__rts_zero_phys_page("));
        assert!(ll.contains("load volatile i64"));
        assert!(ll.contains("store volatile i64"));
        assert!(ll.contains("lshr i64"));

        let clang_candidates = [
            "clang",
            r"C:\Program Files\LLVM\bin\clang.exe",
            r"C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\Llvm\x64\bin\clang.exe",
            r"C:\Program Files\Microsoft Visual Studio\18\Community\VC\Tools\Llvm\x64\bin\clang.exe",
        ];
        if let Some(clang) = clang_candidates
            .iter()
            .find(|c| std::process::Command::new(c).arg("--version").output().is_ok())
        {
            let dir = std::env::temp_dir().join("rtsc_test_88_vmm_obj");
            let _ = std::fs::create_dir_all(&dir);
            let ll_p = dir.join("vmm_test.ll");
            let obj_p = dir.join("vmm_test.o");
            std::fs::write(&ll_p, &ll).unwrap();
            let out = std::process::Command::new(clang)
                .args([
                    "-x",
                    "ir",
                    "-target",
                    "x86_64-unknown-none-elf",
                    "-ffreestanding",
                    "-fno-builtin",
                    "-mno-red-zone",
                    "-mcmodel=kernel",
                    "-mno-mmx",
                    "-mno-sse",
                    "-mno-sse2",
                    "-O2",
                    "-c",
                ])
                .arg(&ll_p)
                .arg("-o")
                .arg(&obj_p)
                .output()
                .expect("clang baremetal vmm");
            assert!(
                out.status.success(),
                "[t88] clang baremetal failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let objdump_path = clang.replace("clang", "llvm-objdump");
            if let Ok(dis) = std::process::Command::new(&objdump_path)
                .args(["-d"])
                .arg(&obj_p)
                .output()
            {
                let d_txt = String::from_utf8_lossy(&dis.stdout);
                assert!(
                    !d_txt.contains("xmm") && !d_txt.contains("ymm") && !d_txt.contains("zmm"),
                    "[t88] Forbidden SSE/AVX instruction found in bare-metal VMM object!"
                );
                assert!(d_txt.contains("rdmsr"), "[t88] Missing rdmsr in disassembly");
                assert!(d_txt.contains("wrmsr"), "[t88] Missing wrmsr in disassembly");
                assert!(d_txt.contains("invlpg"), "[t88] Missing invlpg in disassembly");
            }
        }
    }

    #[test]
    fn test_89_baremetal_context_switch_and_task_stack() {
        let src = r#"
module baremetal.ctx_switch_test;

@component
pub struct TaskState {
    pub count_a: u64,
    pub count_b: u64,
}

@sealed_sig
pub fn worker_a(cpu: cap CpuControl, st: cap MutColumn<TaskState>) {
    while true {
        st[0].count_a = st[0].count_a + 1;
        cpu.switch_task(1, 0);
    }
}

@kernel_entry
@link_section(".text.boot")
@sealed_sig
pub fn kernel_main(
    cpu: cap CpuControl,
    arena: cap StaticArena
) {
    let st: cap MutColumn<TaskState> = arena.alloc_column(1);
    st[0] = TaskState { count_a: 0, count_b: 0 };
    let sp_a: u64 = cpu.prepare_task_stack(1, 0xFFFFFFFFA0002000, worker_a);
    if sp_a != 0 {
        cpu.switch_task(0, 1);
    }
    while true {
        cpu.hlt();
    }
}
"#;
        let (ast_opt, rep) = compile_and_check_baremetal(src, "ctx_switch_test.rts");
        assert_eq!(rep.status, "ok", "[t89] sema failed:\n{}", rep.to_human_terminal());
        let ast = ast_opt.expect("checked ast");
        let ll = codegen_llvm::LlvmIrCodegen::emit_baremetal_llvm_ir(
            &ast,
            codegen_llvm::BaremetalArch::X86_64,
            4,
        );

        assert!(ll.contains("@__rts_task_rsp"));
        assert!(ll.contains("define internal i64 @__rts_prepare_task_stack("));
        assert!(ll.contains("define internal void @__rts_switch_task("));
        assert!(ll.contains("define internal void @__rts_task_entry_baremetal_ctx_switch_test_worker_a("));

        let clang_candidates = [
            "clang",
            r"C:\Program Files\LLVM\bin\clang.exe",
            r"C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\Llvm\x64\bin\clang.exe",
            r"C:\Program Files\Microsoft Visual Studio\18\Community\VC\Tools\Llvm\x64\bin\clang.exe",
        ];
        if let Some(clang) = clang_candidates
            .iter()
            .find(|c| std::process::Command::new(c).arg("--version").output().is_ok())
        {
            let dir = std::env::temp_dir().join("rtsc_test_89_ctx_obj");
            let _ = std::fs::create_dir_all(&dir);
            let ll_p = dir.join("ctx_switch_test.ll");
            let obj_p = dir.join("ctx_switch_test.o");
            std::fs::write(&ll_p, &ll).unwrap();
            let out = std::process::Command::new(clang)
                .args([
                    "-x",
                    "ir",
                    "-target",
                    "x86_64-unknown-none-elf",
                    "-ffreestanding",
                    "-fno-builtin",
                    "-mno-red-zone",
                    "-mcmodel=kernel",
                    "-mno-mmx",
                    "-mno-sse",
                    "-mno-sse2",
                    "-O2",
                    "-c",
                ])
                .arg(&ll_p)
                .arg("-o")
                .arg(&obj_p)
                .output()
                .expect("clang baremetal ctx_switch");
            assert!(
                out.status.success(),
                "[t89] clang baremetal failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let objdump_path = clang.replace("clang", "llvm-objdump");
            if let Ok(dis) = std::process::Command::new(&objdump_path)
                .args(["-d"])
                .arg(&obj_p)
                .output()
            {
                let d_txt = String::from_utf8_lossy(&dis.stdout);
                assert!(
                    !d_txt.contains("xmm") && !d_txt.contains("ymm") && !d_txt.contains("zmm"),
                    "[t89] Forbidden SSE/AVX instruction found in bare-metal ctx_switch object!"
                );
                assert!(d_txt.contains("pushfq"), "[t89] Missing pushfq in __rts_switch_task disassembly");
                assert!(d_txt.contains("popfq"), "[t89] Missing popfq in __rts_switch_task disassembly");
                assert!(d_txt.contains("(%rdi)") && d_txt.contains("(%rsi)"), "[t89] Missing RSP swap in __rts_switch_task disassembly");
            }
        }
    }

    #[test]
    fn test_90_baremetal_tss_ring3_and_syscall() {
        let src = r#"module baremetal.ring3_syscall_test;

@component
pub struct SyscallState {
    pub calls: u64,
    pub last_nr: u64,
}

@sealed_sig
pub fn syscall_dispatch(
    nr: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    cpu: cap CpuControl,
    st: cap MutColumn<SyscallState>
) -> u64 {
    st[0].calls = st[0].calls + 1;
    st[0].last_nr = nr;
    if nr == 60 {
        cpu.finish_user_mode();
        return a0;
    }
    return a1 + a2;
}

@kernel_entry
@link_section(".text.boot")
@sealed_sig
pub fn kernel_main(
    cpu: cap CpuControl,
    idt: cap InterruptTable,
    arena: cap StaticArena
) {
    let st: cap MutColumn<SyscallState> = arena.alloc_column(1);
    st[0] = SyscallState { calls: 0, last_nr: 0 };
    idt.load(cpu);
    cpu.init_syscall(syscall_dispatch);
    let _exit_code: u64 = cpu.enter_user_mode(0x00400000, 0x00404000);
    while true {
        cpu.hlt();
    }
}
"#;
        let (ast_opt, rep) = compile_and_check_baremetal(src, "ring3_syscall_test.rts");
        assert_eq!(rep.status, "ok", "[t90] sema failed:\n{}", rep.to_human_terminal());
        let ast = ast_opt.expect("checked ast");
        let ll = codegen_llvm::LlvmIrCodegen::emit_baremetal_llvm_ir(
            &ast,
            codegen_llvm::BaremetalArch::X86_64,
            4,
        );

        assert!(ll.contains("@__rts_gdt64 = internal global [7 x i64]"));
        assert!(ll.contains("@__rts_tss64"));
        assert!(ll.contains("@__rts_ist1_stack"));
        assert!(ll.contains("@__rts_kernel_ring0_stack"));
        assert!(ll.contains("define internal void @__rts_syscall_entry()"));
        assert!(ll.contains("define internal void @__rts_init_syscall(ptr %handler)"));
        assert!(ll.contains("define internal i64 @__rts_enter_ring3(i64 %user_rip, i64 %user_rsp)"));
        assert!(ll.contains("define internal void @__rts_finish_user_mode()"));
        assert!(
            ll.contains("define internal i64 @__rts_syscall_tramp_baremetal_ring3_syscall_test_syscall_dispatch("),
            "[t90] missing syscall trampoline in IR"
        );

        let clang_candidates = [
            "clang",
            r"C:\Program Files\LLVM\bin\clang.exe",
            r"C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\Llvm\x64\bin\clang.exe",
            r"C:\Program Files\Microsoft Visual Studio\18\Community\VC\Tools\Llvm\x64\bin\clang.exe",
        ];
        if let Some(clang) = clang_candidates
            .iter()
            .find(|c| std::process::Command::new(c).arg("--version").output().is_ok())
        {
            let dir = std::env::temp_dir().join("rtsc_test_90_ring3_obj");
            let _ = std::fs::create_dir_all(&dir);
            let ll_p = dir.join("ring3_syscall_test.ll");
            let obj_p = dir.join("ring3_syscall_test.o");
            std::fs::write(&ll_p, &ll).unwrap();
            let out = std::process::Command::new(clang)
                .args([
                    "-x",
                    "ir",
                    "-target",
                    "x86_64-unknown-none-elf",
                    "-ffreestanding",
                    "-fno-builtin",
                    "-mno-red-zone",
                    "-mcmodel=kernel",
                    "-mno-mmx",
                    "-mno-sse",
                    "-mno-sse2",
                    "-O2",
                    "-c",
                ])
                .arg(&ll_p)
                .arg("-o")
                .arg(&obj_p)
                .output()
                .expect("clang baremetal ring3_syscall");
            assert!(
                out.status.success(),
                "[t90] clang baremetal failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let objdump_path = clang.replace("clang", "llvm-objdump");
            if let Ok(dis) = std::process::Command::new(&objdump_path)
                .args(["-d"])
                .arg(&obj_p)
                .output()
            {
                let d_txt = String::from_utf8_lossy(&dis.stdout);
                assert!(
                    !d_txt.contains("xmm") && !d_txt.contains("ymm") && !d_txt.contains("zmm"),
                    "[t90] Forbidden SSE/AVX instruction found in bare-metal ring3/syscall object!"
                );
                assert!(d_txt.contains("ltr"), "[t90] Missing ltr in disassembly");
                assert!(d_txt.contains("iretq"), "[t90] Missing iretq in disassembly");
                assert!(d_txt.contains("sysret"), "[t90] Missing sysretq/sysret in disassembly");
            }
        }
    }

    #[test]
    fn test_91_userspace_x86_64_and_limine_module_request() {
        // 1. Kernel IR checks: Limine module request -> initrd_addr/initrd_size + canonical RCX check
        let ksrc = r#"module baremetal.limine_mod_test;

@repr_c
pub struct BootInfo {
    pub magic: u64,
    pub hhdm_offset: u64,
    pub fb_width: u32,
    pub fb_height: u32,
    pub initrd_addr: u64,
    pub initrd_size: u64,
}

@sealed_sig
pub fn syscall_dispatch(nr: u64, a0: u64, a1: u64, a2: u64, cpu: cap CpuControl) -> u64 {
    if nr == 60 {
        cpu.finish_user_mode();
        return a0;
    }
    return 0;
}

@kernel_entry
@link_section(".text.boot")
@sealed_sig
pub fn kernel_main(boot: BootInfo, cpu: cap CpuControl, mmu: cap PageTableRoot) {
    cpu.init_syscall(syscall_dispatch);
    let _b: u8 = mmu.read_virt_u8(boot.initrd_addr);
    while true {
        cpu.hlt();
    }
}
"#;
        let (kast_opt, krep) = compile_and_check_baremetal(ksrc, "limine_mod_test.rts");
        assert_eq!(krep.status, "ok", "[t91-kernel] sema failed:\n{}", krep.to_human_terminal());
        let kast = kast_opt.expect("kernel ast");
        let kll = codegen_llvm::LlvmIrCodegen::emit_baremetal_llvm_ir(
            &kast,
            codegen_llvm::BaremetalArch::X86_64,
            4,
        );
        assert!(kll.contains("@__rts_limine_module_req"), "[t91] missing Limine module request");
        assert!(kll.contains("@llvm.used = appending global [8 x ptr]"), "[t91] @llvm.used should have 8 entries");
        assert!(kll.contains("shrq $$47, %rdx"), "[t91] missing canonical RCX check in __rts_syscall_entry");

        // 2. Userspace Ring-3 IR + Clang ELF64 compilation checks
        let usrc = r#"module rts_user.hello_test;

@sealed_sig
pub fn main(sys: cap UserSyscall) -> u64 {
    let ticks: u64 = sys.get_ticks();
    let mut msg: str128 = str128::new();
    msg.push_str("[user/hello] ticks=");
    msg.push_u64(ticks);
    msg.push_str("\n");
    let _n: u64 = sys.write(msg.as_str());
    sys.exit(77);
    return 77;
}
"#;
        let (uast_opt, urep) = compile_and_check_baremetal(usrc, "hello_test.rts");
        assert_eq!(urep.status, "ok", "[t91-user] sema failed:\n{}", urep.to_human_terminal());
        let uast = uast_opt.expect("user ast");
        let ull = codegen_llvm::LlvmIrCodegen::emit_baremetal_llvm_ir(
            &uast,
            codegen_llvm::BaremetalArch::UserspaceX86_64,
            1,
        );
        assert!(ull.contains("define dso_local void @_start() #0 section \".text.start\""));
        assert!(!ull.contains("@__rts_gdt64"), "[t91] userspace must not emit GDT");
        assert!(!ull.contains("@__rts_idt_table"), "[t91] userspace must not emit IDT");

        let clang_candidates = [
            "clang",
            r"C:\Program Files\LLVM\bin\clang.exe",
            r"C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\Llvm\x64\bin\clang.exe",
            r"C:\Program Files\Microsoft Visual Studio\18\Community\VC\Tools\Llvm\x64\bin\clang.exe",
        ];
        if let Some(clang) = clang_candidates
            .iter()
            .find(|c| std::process::Command::new(c).arg("--version").output().is_ok())
        {
            let dir = std::env::temp_dir().join("rtsc_test_91_user_obj");
            let _ = std::fs::create_dir_all(&dir);
            let ll_p = dir.join("hello_test.ll");
            let obj_p = dir.join("hello_test.o");
            std::fs::write(&ll_p, &ull).unwrap();
            let out = std::process::Command::new(clang)
                .args([
                    "-x",
                    "ir",
                    "-target",
                    "x86_64-unknown-none-elf",
                    "-ffreestanding",
                    "-fno-builtin",
                    "-mno-red-zone",
                    "-mcmodel=small",
                    "-mno-mmx",
                    "-mno-sse",
                    "-mno-sse2",
                    "-O2",
                    "-c",
                ])
                .arg(&ll_p)
                .arg("-o")
                .arg(&obj_p)
                .output()
                .expect("clang userspace hello_test");
            assert!(
                out.status.success(),
                "[t91] clang userspace failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let objdump_path = clang.replace("clang", "llvm-objdump");
            if let Ok(dis) = std::process::Command::new(&objdump_path)
                .args(["-d"])
                .arg(&obj_p)
                .output()
            {
                let d_txt = String::from_utf8_lossy(&dis.stdout);
                assert!(
                    !d_txt.contains("xmm") && !d_txt.contains("ymm") && !d_txt.contains("zmm"),
                    "[t91] Forbidden SSE/AVX instruction found in userspace object!"
                );
                assert!(d_txt.contains("syscall"), "[t91] Missing syscall in userspace object");
                assert!(!d_txt.contains("lgdt"), "[t91] Privileged lgdt found in userspace object");
                assert!(!d_txt.contains("lidt"), "[t91] Privileged lidt found in userspace object");
                assert!(!d_txt.contains("hlt"), "[t91] Privileged hlt found in userspace object");
            }
        }
    }

    #[test]
    fn test_92_preemptive_ring3_and_userspace_arena() {
        let ksrc = r#"module baremetal.preempt_ring3_test;

@component
pub struct ProcTracker {
    pub cur_slot: u32,
    pub switches: u64,
}

@sealed_sig
pub fn irq0_preempt(
    cur_rsp: u64,
    cpu: cap CpuControl,
    mmu: cap PageTableRoot,
    pic1: cap PortIO<0x20>,
    tr: cap MutColumn<ProcTracker>
) -> u64 {
    pic1.out_u8(0, 0x20);
    let cs: u64 = mmu.read_virt_u64(cur_rsp + 128);
    if (cs & 3) != 3 {
        return cur_rsp;
    }
    tr[0].switches = tr[0].switches + 1;
    return cur_rsp;
}

@kernel_entry
@link_section(".text.boot")
@sealed_sig
pub fn kernel_main(
    cpu: cap CpuControl,
    idt: cap InterruptTable,
    mmu: cap PageTableRoot,
    arena: cap StaticArena
) {
    let tr: cap MutColumn<ProcTracker> = arena.alloc_column(1);
    tr[0] = ProcTracker { cur_slot: 0, switches: 0 };
    idt.register_preempt_handler(0x20, irq0_preempt);
    idt.load(cpu);
    let ktop: u64 = cpu.proc_kstack_top(0);
    cpu.set_kernel_stack(ktop);
    let fr: u64 = cpu.prepare_user_frame(0, 0x00400000, 0x00800FF0);
    let _rc: u64 = cpu.run_user_frame(fr);
    while true {
        cpu.hlt();
    }
}
"#;
        let (kast_opt, krep) = compile_and_check_baremetal(ksrc, "preempt_ring3_test.rts");
        assert_eq!(krep.status, "ok", "[t92-kernel] sema failed:\n{}", krep.to_human_terminal());
        let kast = kast_opt.expect("kernel ast");
        let kll = codegen_llvm::LlvmIrCodegen::emit_baremetal_llvm_ir(
            &kast,
            codegen_llvm::BaremetalArch::X86_64,
            4,
        );
        assert!(kll.contains("@__rts_proc_kstacks"));
        assert!(kll.contains("@__rts_active_kstack_top"));
        assert!(kll.contains("define internal void @__rts_preempt_isr_baremetal_preempt_ring3_test_irq0_preempt("));
        assert!(kll.contains("define internal void @__rts_set_kernel_stack("));
        assert!(kll.contains("define internal i64 @__rts_prepare_user_frame("));
        assert!(kll.contains("define internal i64 @__rts_run_user_frame("));
        assert!(kll.contains("define internal void @__rts_resume_user_frame("));

        let usrc = r#"module rts_user.proc_arena_test;

@component
pub struct ProcCell {
    pub magic: u64,
}

@sealed_sig
pub fn main(sys: cap UserSyscall, arena: cap StaticArena) -> u64 {
    let cell: cap MutColumn<ProcCell> = arena.alloc_column(1);
    cell[0] = ProcCell { magic: 0x1111111122222222 };
    let pid: u64 = sys.get_pid();
    let ticks: u64 = sys.get_ticks();
    let mut msg: str128 = str128::new();
    msg.push_str("[proc] pid=");
    msg.push_u64(pid);
    msg.push_str(" ticks=");
    msg.push_u64(ticks);
    msg.push_str("\n");
    let _w: u64 = sys.write(msg.as_str());
    sys.exit(11);
    return 11;
}
"#;
        let (uast_opt, urep) = compile_and_check_baremetal(usrc, "proc_arena_test.rts");
        assert_eq!(urep.status, "ok", "[t92-user] sema failed:\n{}", urep.to_human_terminal());
        let uast = uast_opt.expect("user ast");
        let ull = codegen_llvm::LlvmIrCodegen::emit_baremetal_llvm_ir(
            &uast,
            codegen_llvm::BaremetalArch::UserspaceX86_64,
            1,
        );

        let clang_candidates = [
            "clang",
            r"C:\Program Files\LLVM\bin\clang.exe",
            r"C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\Llvm\x64\bin\clang.exe",
            r"C:\Program Files\Microsoft Visual Studio\18\Community\VC\Tools\Llvm\x64\bin\clang.exe",
        ];
        if let Some(clang) = clang_candidates
            .iter()
            .find(|c| std::process::Command::new(c).arg("--version").output().is_ok())
        {
            let dir = std::env::temp_dir().join("rtsc_test_92_preempt_obj");
            let _ = std::fs::create_dir_all(&dir);
            let kll_p = dir.join("preempt_k.ll");
            let ko_p = dir.join("preempt_k.o");
            std::fs::write(&kll_p, &kll).unwrap();
            let kout = std::process::Command::new(clang)
                .args([
                    "-x", "ir", "-target", "x86_64-unknown-none-elf",
                    "-ffreestanding", "-fno-builtin", "-mno-red-zone",
                    "-mcmodel=kernel", "-mno-mmx", "-mno-sse", "-mno-sse2", "-O2", "-c",
                ])
                .arg(&kll_p).arg("-o").arg(&ko_p)
                .output().expect("clang preempt kernel");
            assert!(kout.status.success(), "[t92] kernel clang failed:\n{}", String::from_utf8_lossy(&kout.stderr));

            let ull_p = dir.join("proc_u.ll");
            let uo_p = dir.join("proc_u.o");
            std::fs::write(&ull_p, &ull).unwrap();
            let uout = std::process::Command::new(clang)
                .args([
                    "-x", "ir", "-target", "x86_64-unknown-none-elf",
                    "-ffreestanding", "-fno-builtin", "-mno-red-zone",
                    "-mcmodel=small", "-mno-mmx", "-mno-sse", "-mno-sse2", "-O2", "-c",
                ])
                .arg(&ull_p).arg("-o").arg(&uo_p)
                .output().expect("clang preempt user");
            assert!(uout.status.success(), "[t92] user clang failed:\n{}", String::from_utf8_lossy(&uout.stderr));

            let objdump_path = clang.replace("clang", "llvm-objdump");
            if let Ok(dis) = std::process::Command::new(&objdump_path).args(["-d"]).arg(&ko_p).output() {
                let d_txt = String::from_utf8_lossy(&dis.stdout);
                assert!(!d_txt.contains("xmm") && !d_txt.contains("ymm") && !d_txt.contains("zmm"));
            }
            if let Ok(dis) = std::process::Command::new(&objdump_path).args(["-d"]).arg(&uo_p).output() {
                let d_txt = String::from_utf8_lossy(&dis.stdout);
                assert!(!d_txt.contains("xmm") && !d_txt.contains("ymm") && !d_txt.contains("zmm"));
                assert!(d_txt.contains("syscall"));
            }
        }
    }

    #[test]
    fn test_93_userspace_generic_syscall_and_frame_rsp() {
        let ksrc = r#"module baremetal.syscall_frame_rsp_test;

@sealed_sig
pub fn syscall_entry(
    nr: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    cpu: cap CpuControl
) -> u64 {
    let f: u64 = cpu.syscall_frame_rsp();
    return f + nr + a0 + a1 + a2;
}

@kernel_entry
@sealed_sig
pub fn kernel_main(cpu: cap CpuControl) {
    cpu.init_syscall(syscall_entry);
    cpu.halt();
}
"#;
        let usrc = r#"module userspace.generic_syscall_test;

@sealed_sig
pub fn main(sys: cap UserSyscall) -> u64 {
    let mut buf: str64 = str64::new();
    buf.push_byte(104 as u8);
    buf.push_byte(105 as u8);
    let r1: u64 = sys.call_str(5, buf.as_str(), 42);
    let r2: u64 = sys.call(7, 0, r1, 0);
    sys.exit(r2);
    return r2;
}
"#;
        let (kast_opt, krep) = compile_and_check_baremetal(ksrc, "t93_kernel.rts");
        assert_eq!(krep.status, "ok", "{}", krep.to_human_terminal());
        let kast = kast_opt.expect("kernel ast");
        let kll = codegen_llvm::LlvmIrCodegen::emit_baremetal_llvm_ir(
            &kast,
            codegen_llvm::BaremetalArch::X86_64,
            1,
        );
        assert!(kll.contains("@__rts_active_syscall_frame"));
        assert!(kll.contains("@__rts_syscall_frame_rsp"));
        assert!(kll.contains("pushq $$0x1B"));
        assert!(kll.contains("pushq $$0x23"));
        assert!(kll.contains("movq %rsp, %gs:16"));

        let (uast_opt, urep) = compile_and_check_baremetal(usrc, "t93_user.rts");
        assert_eq!(urep.status, "ok", "{}", urep.to_human_terminal());
        let uast = uast_opt.expect("user ast");
        let ull = codegen_llvm::LlvmIrCodegen::emit_baremetal_llvm_ir(
            &uast,
            codegen_llvm::BaremetalArch::UserspaceX86_64,
            1,
        );
        assert!(ull.contains("call void @__rts_fixed_str_push_byte"));
        assert!(ull.contains("call i64 asm sideeffect \"syscall\""));

        let clang_candidates = [
            "clang",
            r"C:\Program Files\LLVM\bin\clang.exe",
            r"C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\Llvm\x64\bin\clang.exe",
            r"C:\Program Files\Microsoft Visual Studio\18\Community\VC\Tools\Llvm\x64\bin\clang.exe",
        ];
        if let Some(clang) = clang_candidates
            .iter()
            .find(|c| std::process::Command::new(c).arg("--version").output().is_ok())
        {
            let dir = std::env::temp_dir().join("rtsc_test_93_syscall_frame");
            let _ = std::fs::create_dir_all(&dir);
            let kll_p = dir.join("t93_k.ll");
            let ko_p = dir.join("t93_k.o");
            std::fs::write(&kll_p, &kll).unwrap();
            let kout = std::process::Command::new(&clang)
                .args([
                    "-x", "ir", "-target", "x86_64-unknown-none-elf",
                    "-ffreestanding", "-fno-builtin", "-mno-red-zone",
                    "-mcmodel=kernel", "-mno-mmx", "-mno-sse", "-mno-sse2", "-O2", "-c",
                ])
                .arg(&kll_p).arg("-o").arg(&ko_p)
                .output().expect("clang t93 kernel");
            assert!(kout.status.success(), "[t93] kernel clang failed:\n{}", String::from_utf8_lossy(&kout.stderr));

            let ull_p = dir.join("t93_u.ll");
            let uo_p = dir.join("t93_u.o");
            std::fs::write(&ull_p, &ull).unwrap();
            let uout = std::process::Command::new(&clang)
                .args([
                    "-x", "ir", "-target", "x86_64-unknown-none-elf",
                    "-ffreestanding", "-fno-builtin", "-mno-red-zone",
                    "-mcmodel=small", "-mno-mmx", "-mno-sse", "-mno-sse2", "-O2", "-c",
                ])
                .arg(&ull_p).arg("-o").arg(&uo_p)
                .output().expect("clang t93 user");
            assert!(uout.status.success(), "[t93] user clang failed:\n{}", String::from_utf8_lossy(&uout.stderr));
        }
    }

    fn compile_c99_and_run(source: &str, tag: &str) -> (String, Option<String>) {
        let (ast_opt, rep) = compile_and_check(source, &format!("{}.rts", tag));
        assert_eq!(
            rep.status,
            "ok",
            "[{}] sema failed:\n{}",
            tag,
            rep.to_human_terminal()
        );
        let checked = ast_opt.expect("AST after check");
        let c99 = codegen_native::NativeCodegen::emit_c99(&checked);

        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        let stdout_opt = if let Some(clang) = find_test_clang() {
            let work_dir = std::env::temp_dir().join(format!("rtsc_fase1_{}", tag));
            let _ = std::fs::create_dir_all(&work_dir);
            let c_src = work_dir.join(format!("{}.c", tag));
            let c_exe = work_dir.join(format!("{}.exe", tag));
            std::fs::write(&c_src, c99.as_bytes()).unwrap();

            let comp = std::process::Command::new(&clang)
                .args([
                    "-std=c11",
                    "-O3",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                ])
                .arg(&c_src)
                .arg("-o")
                .arg(&c_exe)
                .output()
                .unwrap();
            assert!(
                comp.status.success(),
                "[{}] clang C11 failed:\n{}",
                tag,
                String::from_utf8_lossy(&comp.stderr)
            );

            let run = std::process::Command::new(&c_exe)
                .current_dir(&work_dir)
                .output()
                .unwrap();
            assert!(
                run.status.success(),
                "[{}] C11 binary exited non-zero ({:?}): stdout={} stderr={}",
                tag,
                run.status.code(),
                String::from_utf8_lossy(&run.stdout),
                String::from_utf8_lossy(&run.stderr)
            );
            Some(String::from_utf8_lossy(&run.stdout).to_string())
        } else {
            None
        };
        #[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
        let stdout_opt: Option<String> = None;

        (c99, stdout_opt)
    }

    #[test]
    fn test_88_fase1_str_o1_slicing_equality_and_growable_string() {
        let src = r#"
module fase1.strings;

pub fn main() {
    let raw: str = "fn lexer_main(x: i32)";
    let v: StrView = StrView::from(raw);
    let kw: StrView = v[0..2];
    let ident: StrView = raw[3..13];
    let tail: StrView = v[14..];
    let head: StrView = v[..2];

    let b0: u8 = raw[0];
    let b1: u8 = v[1];
    let kw_ok: bool = (kw == "fn") && (kw == head) && (kw != "let");
    let ident_ok: bool = (ident == "lexer_main") && ident.starts_with("lexer") && ident.ends_with("main");
    let tail_ok: bool = (tail == "x: i32)");

    let mut out: String = String::with_capacity(16);
    let mut i: usize = 0;
    while i < 60 {
        out.push_str("int x = ");
        out.push_i32((i as i32));
        out.push_byte(59);
        out.push_byte(10);
        i = i + 1;
    }
    let big_len: usize = out.len();
    let big_b0: u8 = out[0];
    let first_line: StrView = out[0..10];
    let line_ok: bool = (first_line == "int x = 0;");

    let mut copy_s: String = String::from(ident);
    copy_s.push_str("_ok");
    let eq_ok: bool = (copy_s == "lexer_main_ok") && (copy_s.as_str() == "lexer_main_ok");

    if kw_ok && ident_ok && tail_ok && line_ok && eq_ok && b0 == 102 && b1 == 110 && big_b0 == 105 && big_len > 500 {
        io::println("STR_OK");
        io::print_u32("BIG_LEN", (big_len as u32));
    }
    out.free();
    copy_s.free();
}
"#;
        let (c99, stdout_opt) = compile_c99_and_run(src, "t88_strings");
        assert!(c99.contains("rts_str_view_t"));
        assert!(c99.contains("rts_string_t"));
        assert!(c99.contains("rts_str_view_eq("));
        if let Some(out) = stdout_opt {
            assert!(out.contains("STR_OK"), "Unexpected stdout:\n{}", out);
        }

        // Sema guard: mutating immutable String must trigger RTS-E0405
        let bad_immut = r#"
module bad.str_mut;
pub fn main() {
    let s: String = String::new();
    s.push_byte(65);
}
"#;
        let (_, rep) = compile_and_check(bad_immut, "bad_str_mut.rts");
        assert_eq!(rep.status, "error");
        assert!(
            rep.diagnostics.iter().any(|d| d.error_code == "RTS-E0405"),
            "Expected RTS-E0405 on immutable String mutation, got:\n{}",
            rep.to_human_terminal()
        );
    }

    #[test]
    fn test_89_fase1_tagged_enums_struct_payloads_and_sequential_match() {
        // Notice: `enum Expr` references `struct BinExpr` declared AFTER it (topological ordering test)
        // and `main` performs TWO sequential `match` statements at the same indent level!
        let src = r#"
module fase1.enums_match;

pub enum Expr {
    KwFn,
    Ident(StrView),
    IntLit(i64),
    BinOp(BinExpr),
}

pub struct BinExpr {
    pub lhs: i32,
    pub op: u8,
    pub rhs: i32,
}

pub struct StmtNode {
    pub id: u32,
    pub expr: Expr,
}

pub fn eval_expr(e: Expr) -> i32 {
    let mut acc: i32 = 0;
    match e {
        Expr::KwFn => {
            acc = 1;
        }
        Expr::Ident(sv) => {
            if sv == "main" {
                acc = 10;
            } else {
                acc = (sv.len() as i32);
            }
        }
        Expr::IntLit(n) => {
            acc = (n as i32);
        }
        Expr::BinOp(b) => {
            if b.op == 43 {
                acc = b.lhs + b.rhs;
            } else {
                acc = b.lhs - b.rhs;
            }
        }
    }
    return acc;
}

pub fn main() {
    let e1: Expr = Expr::Ident(StrView::from("main"));
    let e2: Expr = Expr::BinOp(BinExpr { lhs: 17, op: 43, rhs: 25 });
    let node: StmtNode = StmtNode { id: 1, expr: e2 };

    let mut r1: i32 = 0;
    match e1 {
        Expr::Ident(name) => {
            if name == "main" {
                r1 = 100;
            }
        }
        _ => {
            r1 = -1;
        }
    }

    let mut r2: i32 = 0;
    match node.expr {
        Expr::BinOp(b) => {
            r2 = b.lhs + b.rhs;
        }
        _ => {
            r2 = -1;
        }
    }

    let r3: i32 = eval_expr(Expr::IntLit(7));
    if r1 == 100 && r2 == 42 && r3 == 7 {
        io::println("ENUM_MATCH_OK");
    }
}
"#;
        let (c99, stdout_opt) = compile_c99_and_run(src, "t89_enums");
        // Topological sort must declare BinExpr_t before Expr_t
        let bin_pos = c99.find("struct BinExpr_s {").expect("BinExpr struct");
        let expr_pos = c99.find("/* Enum: Expr */").expect("Expr enum");
        assert!(
            bin_pos < expr_pos,
            "BinExpr must be emitted before Expr when Expr holds BinExpr payload"
        );
        if let Some(out) = stdout_opt {
            assert!(out.contains("ENUM_MATCH_OK"), "Unexpected stdout:\n{}", out);
        }

        // Sema guards: wrong payload type & unknown variant & binding on unit variant
        let bad_enum = r#"
module bad.enum_checks;
pub enum Tok {
    Eof,
    Num(i32),
}
pub fn main() {
    let a: Tok = Tok::Num("oops");
    match a {
        Tok::Eof(x) => {
            let _z: i32 = 0;
        }
        Tok::Ghost => {
            let _z: i32 = 0;
        }
        _ => {}
    }
}
"#;
        let (_, rep) = compile_and_check(bad_enum, "bad_enum.rts");
        assert_eq!(rep.status, "error");
        let e301 = rep
            .diagnostics
            .iter()
            .filter(|d| d.error_code == "RTS-E0301")
            .count();
        assert!(
            e301 >= 2,
            "Expected >=2 RTS-E0301 enum payload/variant errors, got:\n{}",
            rep.to_human_terminal()
        );
    }

    #[test]
    fn test_90_fase1_growable_vec_and_generic_monomorphization() {
        let src = r#"
module fase1.vec_generics;

pub struct Pair<A, B> {
    pub first: A,
    pub second: B,
}

pub struct Stack<T> {
    pub items: Vec<T>,
}

pub fn identity<T>(x: T) -> T {
    return x;
}

pub fn stack_push<T>(s: inout Stack<T>, val: T) {
    s.items.push(val);
}

pub fn stack_pop<T>(s: inout Stack<T>) -> T {
    return s.items.pop();
}

pub enum Tok {
    Kw,
    Num(i32),
}

pub fn main() {
    let mut nums: Vec<i32> = Vec::with_capacity(4);
    let mut i: i32 = 0;
    while i < 100 {
        nums.push(i * 2);
        i = i + 1;
    }
    nums[10] = 777;
    let v10: i32 = nums[10];
    let popped: i32 = nums.pop();
    let nlen: usize = nums.len();

    let mut toks: Vec<Tok> = Vec::new();
    toks.push(Tok::Kw);
    toks.push(Tok::Num(42));
    let mut tok_val: i32 = 0;
    match toks[1] {
        Tok::Num(n) => {
            tok_val = n;
        }
        Tok::Kw => {
            tok_val = -1;
        }
    }

    let p: Pair<u32, StrView> = Pair { first: 123, second: StrView::from("hello") };
    let id_int: i32 = identity::<i32>(99);
    let mut st: Stack<i32> = Stack::<i32> { items: Vec::new() };
    stack_push(st, 11);
    stack_push(st, 22);
    let top: i32 = stack_pop(st);

    if v10 == 777 && popped == 198 && nlen == 99 && tok_val == 42 && p.first == 123 && p.second == "hello" && id_int == 99 && top == 22 {
        io::println("VEC_MONO_OK");
    }

    nums.free();
    toks.free();
    st.items.free();
}
"#;
        let (c99, stdout_opt) = compile_c99_and_run(src, "t90_vec_mono");
        assert!(c99.contains("Pair__u32__StrView"));
        assert!(c99.contains("Stack__i32"));
        assert!(c99.contains("identity__i32"));
        assert!(c99.contains("rts_vec_push_"));
        if let Some(out) = stdout_opt {
            assert!(out.contains("VEC_MONO_OK"), "Unexpected stdout:\n{}", out);
        }

        // Sema guard: mutating immutable Vec must trigger RTS-E0405
        let bad_vec = r#"
module bad.vec_mut;
pub fn main() {
    let v: Vec<i32> = Vec::new();
    v.push(1);
}
"#;
        let (_, rep) = compile_and_check(bad_vec, "bad_vec.rts");
        assert_eq!(rep.status, "error");
        assert!(
            rep.diagnostics.iter().any(|d| d.error_code == "RTS-E0405"),
            "Expected RTS-E0405 on immutable Vec mutation, got:\n{}",
            rep.to_human_terminal()
        );
    }

    #[test]
    fn test_91_fase1_raw_pointers_heap_alloc_and_bump_arena() {
        let src = r#"
module fase1.raw_ptrs;

pub struct AstNode {
    pub kind: i32,
    pub val: i32,
    pub next: *mut AstNode,
}

pub fn sum_list(head: *AstNode) -> i32 {
    let mut cur: *AstNode = head;
    let mut sum: i32 = 0;
    while cur != null {
        sum = sum + cur->val;
        cur = (*cur).next;
    }
    return sum;
}

pub fn main() {
    // 1. Dynamic heap alloc + linked list via *mut AstNode + null + ptr->field + (*ptr).field
    let n1: *mut AstNode = mem::alloc::<AstNode>(1);
    let n2: *mut AstNode = mem::alloc::<AstNode>(1);
    n1->kind = 1;
    n1->val = 15;
    n1->next = n2;
    (*n2).kind = 2;
    (*n2).val = 27;
    n2->next = null;
    let list_sum: i32 = sum_list(n1);

    // 2. Dynamic array alloc + realloc + indexing
    let mut arr: *mut i32 = mem::alloc::<i32>(2);
    arr[0] = 10;
    arr[1] = 20;
    arr = mem::realloc::<i32>(arr, 4);
    arr[2] = 30;
    arr[3] = 40;
    let arr_sum: i32 = arr[0] + arr[1] + arr[2] + arr[3];

    // 3. Address-of (& / &mut) + deref write (*p = v)
    let mut local_x: i32 = 5;
    let px: *mut i32 = &mut local_x;
    *px = 99;
    let ro_x: *i32 = &local_x;
    let deref_val: i32 = *ro_x;

    // 4. Native BumpArena for compiler AST allocation + O(1) reset
    let mut arena: BumpArena = BumpArena::new(4096);
    let a1: *mut AstNode = mem::arena_alloc::<AstNode>(arena, 1);
    let a2: *mut AstNode = mem::arena_alloc::<AstNode>(arena, 1);
    a1->val = 100;
    a1->next = a2;
    a2->val = 200;
    a2->next = null;
    let arena_sum: i32 = sum_list(a1);
    let used_before: usize = arena.used();
    arena.reset();
    let used_after: usize = arena.used();
    let node_sz: usize = mem::size_of::<AstNode>();

    if list_sum == 42 && arr_sum == 100 && deref_val == 99 && arena_sum == 300 && used_before >= node_sz && used_after == 0 && !mem::is_null(n1) {
        io::println("RAW_PTR_ARENA_OK");
    }

    mem::free(n1);
    mem::free(n2);
    mem::free(arr);
    arena.free();
}
"#;
        let (c99, stdout_opt) = compile_c99_and_run(src, "t91_raw_ptrs");
        assert!(c99.contains("typedef struct AstNode_s AstNode_t;"));
        assert!(c99.contains("rts_bump_arena_t"));
        assert!(c99.contains("calloc(") && c99.contains("realloc("));
        if let Some(out) = stdout_opt {
            assert!(
                out.contains("RAW_PTR_ARENA_OK"),
                "Unexpected stdout:\n{}",
                out
            );
        }

        // Sema guard: writing through immutable `*T` must trigger RTS-E0405
        let bad_ptr = r#"
module bad.ptr_write;
pub struct Node { pub v: i32 }
pub fn touch(p: *Node, x: *i32) {
    p->v = 10;
    *x = 20;
}
"#;
        let (_, rep) = compile_and_check(bad_ptr, "bad_ptr.rts");
        assert_eq!(rep.status, "error");
        let e405 = rep
            .diagnostics
            .iter()
            .filter(|d| d.error_code == "RTS-E0405")
            .count();
        assert!(
            e405 >= 2,
            "Expected >=2 RTS-E0405 errors writing through immutable *T, got:\n{}",
            rep.to_human_terminal()
        );
    }

    #[test]
    fn test_92_fase2_cli_argc_argv_stderr_and_exit() {
        let src = r#"
module fase2.cli;

pub fn main(argc: i32, argv: *str) -> i32 {
    let n: usize = env::args_count();
    let a1: str = env::arg(1);
    let a2: str = env::arg(2);
    let raw1: str = argv[1];
    let mut all_args: Vec<str> = env::args();
    let mut env_val: String = env::get("RTS_FASE2_TOKEN");
    let has_env: bool = env::has("RTS_FASE2_TOKEN");

    io::print("STDOUT_ARGS:");
    io::println(a1);
    io::println(a2);
    io::eprint("STDERR_TAG:");
    io::eprintln(env_val);

    let ok: bool = (argc == 4)
        && (n == 4)
        && (all_args.len() == 4)
        && (a1 == "--mode")
        && (raw1 == "--mode")
        && (a2 == "compile")
        && (all_args[3] == "hello.rts")
        && has_env
        && (env_val == "ok_token_92");

    env_val.free();
    all_args.free();
    if ok {
        process::exit(42);
    }
    return 1;
}
"#;
        let (ast_opt, rep) = compile_and_check(src, "t92_cli.rts");
        assert_eq!(rep.status, "ok", "sema failed:\n{}", rep.to_human_terminal());
        let checked = ast_opt.unwrap();
        let c99 = codegen_native::NativeCodegen::emit_c99(&checked);
        assert!(c99.contains("int main(int argc, char** argv)"));
        assert!(c99.contains("rts_io_write_view(stderr,"));

        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        if let Some(clang) = find_test_clang() {
            let work_dir = std::env::temp_dir().join("rtsc_fase2_t92");
            let _ = std::fs::create_dir_all(&work_dir);
            let c_src = work_dir.join("t92_cli.c");
            let c_exe = work_dir.join("t92_cli.exe");
            std::fs::write(&c_src, c99.as_bytes()).unwrap();

            let comp = std::process::Command::new(&clang)
                .args(["-std=c11", "-O3", "-Wall", "-Wextra", "-Werror"])
                .arg(&c_src)
                .arg("-o")
                .arg(&c_exe)
                .output()
                .unwrap();
            assert!(
                comp.status.success(),
                "[t92] clang failed:\n{}",
                String::from_utf8_lossy(&comp.stderr)
            );

            let run = std::process::Command::new(&c_exe)
                .args(["--mode", "compile", "hello.rts"])
                .env("RTS_FASE2_TOKEN", "ok_token_92")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&run.stdout);
            let stderr = String::from_utf8_lossy(&run.stderr);
            assert_eq!(
                run.status.code(),
                Some(42),
                "[t92] expected exit code 42, got {:?}\nstdout={}\nstderr={}",
                run.status.code(),
                stdout,
                stderr
            );
            assert!(stdout.contains("STDOUT_ARGS:--mode"), "stdout={}", stdout);
            assert!(stdout.contains("compile"), "stdout={}", stdout);
            assert!(
                stderr.contains("STDERR_TAG:ok_token_92"),
                "stderr={}",
                stderr
            );
        }
    }

    #[test]
    fn test_93_fase2_dynamic_fs_string_and_bytes() {
        let src = r#"
module fase2.dyn_fs;

pub fn main(fs_cap: cap FileSystem) {
    let dir_ok: bool = fs::create_dir("dyn_fs_out");
    let mut payload: String = String::with_capacity(64);
    let mut i: usize = 0;
    while i < 300 {
        payload.push_str("line_");
        payload.push_u32((i as u32));
        payload.push_str(": let x = 12345;\n");
        i = i + 1;
    }

    let path_txt: str = "dyn_fs_out/sample_big.rts";
    let wrote: bool = fs::write_string(path_txt, payload);
    let exists_now: bool = fs::exists(path_txt);
    let fsz: u64 = fs::file_size(path_txt);
    let mut loaded: String = fs::read_to_string(path_txt);
    let mut cap_loaded: String = fs_cap.read_to_string(path_txt);

    let mut bin: Vec<u8> = Vec::new();
    bin.push(0xDE);
    bin.push(0xAD);
    bin.push(0xBE);
    bin.push(0xEF);
    let path_bin: str = "dyn_fs_out/sample.bin";
    let wrote_bin: bool = fs::write_bytes(path_bin, bin);
    let mut read_bin: Vec<u8> = fs::read_to_bytes(path_bin);

    let ok: bool = dir_ok
        && wrote
        && exists_now
        && (fsz == (payload.len() as u64))
        && (loaded.len() > 6000)
        && (loaded == payload)
        && (cap_loaded == payload)
        && wrote_bin
        && (read_bin.len() == 4)
        && (read_bin[0] == 0xDE)
        && (read_bin[3] == 0xEF);

    let rm1: bool = fs::remove_file(path_txt);
    let rm2: bool = fs::remove_file(path_bin);
    if ok && rm1 && rm2 && !fs::exists(path_txt) {
        io::println("DYN_FS_OK");
    }

    payload.free();
    loaded.free();
    cap_loaded.free();
    bin.free();
    read_bin.free();
}
"#;
        let (c99, stdout_opt) = compile_c99_and_run(src, "t93_dyn_fs");
        assert!(c99.contains("rts_fs_dyn_read_to_string("));
        assert!(c99.contains("rts_fs_dyn_read_to_bytes("));
        if let Some(out) = stdout_opt {
            assert!(out.contains("DYN_FS_OK"), "Unexpected stdout:\n{}", out);
        }
    }

    #[test]
    fn test_94_fase2_external_process_command_and_baremetal_guard() {
        // Real mini self-hosted compiler driver in .rts:
        // Writes a C file to disk, spawns clang via Command::new(...) to build an .exe,
        // runs that compiled .exe via Command::output(), and verifies its stdout + exit code!
        let src = r##"
module fase2.process_driver;

pub fn main() -> i32 {
    let clang_bin: str = env::arg(1);
    let c_path: str = "mini_target.c";
    let exe_path: str = "mini_target.exe";

    let mut c_code: String = String::new();
    c_code.push_str("#include <stdio.h>\nint main(void) { printf(\"HELLO_FROM_CHILD_EXE\\n\"); return 0; }\n");
    let wrote: bool = fs::write_string(c_path, c_code);
    c_code.free();
    if !wrote {
        io::eprintln("ERR_WRITE_C");
        return 2;
    }

    let mut cc: Command = Command::new(clang_bin);
    cc.arg("-std=c11");
    cc.arg(c_path);
    cc.arg("-o");
    cc.arg(exe_path);
    let cc_status: i32 = cc.status();
    cc.free();
    if cc_status != 0 {
        io::eprintln("ERR_CLANG_COMPILE");
        return 3;
    }

    let mut child: Command = Command::new(exe_path);
    let mut child_out: String = child.output();
    let child_rc: i32 = child.last_exit_code();
    child.free();

    let ok: bool = (child_rc == 0) && child_out.starts_with("HELLO_FROM_CHILD_EXE");
    child_out.free();
    fs::remove_file(c_path);
    fs::remove_file(exe_path);

    if ok {
        io::println("PROCESS_PIPELINE_OK");
        return 0;
    }
    return 4;
}
"##;
        let (ast_opt, rep) = compile_and_check(src, "t94_proc.rts");
        assert_eq!(rep.status, "ok", "sema failed:\n{}", rep.to_human_terminal());
        let checked = ast_opt.unwrap();
        let c99 = codegen_native::NativeCodegen::emit_c99(&checked);
        assert!(c99.contains("rts_command_new("));
        assert!(c99.contains("rts_command_status("));
        assert!(c99.contains("rts_command_output("));

        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        if let Some(clang) = find_test_clang() {
            let work_dir = std::env::temp_dir().join("rtsc_fase2_t94");
            let _ = std::fs::create_dir_all(&work_dir);
            let c_src = work_dir.join("t94_proc.c");
            let c_exe = work_dir.join("t94_proc.exe");
            std::fs::write(&c_src, c99.as_bytes()).unwrap();

            let comp = std::process::Command::new(&clang)
                .args(["-std=c11", "-O3", "-Wall", "-Wextra", "-Werror"])
                .arg(&c_src)
                .arg("-o")
                .arg(&c_exe)
                .output()
                .unwrap();
            assert!(
                comp.status.success(),
                "[t94] clang failed:\n{}",
                String::from_utf8_lossy(&comp.stderr)
            );

            let run = std::process::Command::new(&c_exe)
                .current_dir(&work_dir)
                .arg(clang.to_string_lossy().as_ref())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&run.stdout);
            let stderr = String::from_utf8_lossy(&run.stderr);
            assert!(
                run.status.success(),
                "[t94] process driver failed ({:?}): stdout={} stderr={}",
                run.status.code(),
                stdout,
                stderr
            );
            assert!(
                stdout.contains("PROCESS_PIPELINE_OK"),
                "[t94] unexpected stdout:\n{}",
                stdout
            );
        }

        // Bare-metal guard: env/fs/process/Command must trigger RTS-E0801
        let bad_bm = r#"
module bad.bm_sys;
@kernel_entry
@sealed_sig
pub fn kernel_main() {
    let _a: str = env::arg(0);
    let _s: String = fs::read_to_string("a.rts");
    let mut c: Command = Command::new("clang");
    process::exit(0);
}
"#;
        let (_, bm_rep) = compile_and_check_baremetal(bad_bm, "bad_bm_sys.rts");
        assert_eq!(bm_rep.status, "error");
        let e801 = bm_rep
            .diagnostics
            .iter()
            .filter(|d| d.error_code == "RTS-E0801")
            .count();
        assert!(
            e801 >= 4,
            "Expected >=4 RTS-E0801 bare-metal errors, got:\n{}",
            bm_rep.to_human_terminal()
        );
    }

    #[test]
    fn test_95_fase3_function_pointers_callbacks_and_structs() {
        let src = r#"
module fase3.fn_ptrs;

pub struct Dispatcher {
    pub transform: fn(i32) -> i32,
}

pub fn add_pair(a: i32, b: i32) -> i32 {
    return a + b;
}

pub fn mul_pair(a: i32, b: i32) -> i32 {
    return a * b;
}

pub fn double_val(x: i32) -> i32 {
    return x * 2;
}

pub fn apply_binary(op: fn(i32, i32) -> i32, x: i32, y: i32) -> i32 {
    return op(x, y);
}

pub fn main() {
    let f_add: fn(i32, i32) -> i32 = add_pair;
    let r1: i32 = apply_binary(f_add, 19, 23);
    let r2: i32 = apply_binary(mul_pair, 6, 7);
    let d: Dispatcher = Dispatcher { transform: double_val };
    let cb: fn(i32) -> i32 = d.transform;
    let r3: i32 = cb(21);

    if r1 == 42 && r2 == 42 && r3 == 42 {
        io::println("FNPTR_OK");
    }
}
"#;
        let (c99, stdout_opt) = compile_c99_and_run(src, "t95_fnptr");
        assert!(c99.contains("typedef int32_t (*rts_fnptr_"));
        if let Some(out) = stdout_opt {
            assert!(out.contains("FNPTR_OK"), "Unexpected stdout:\n{}", out);
        }

        // Sema guard: calling function pointer with wrong arg count/type must emit RTS-E0301
        let bad_fp = r#"
module bad.fnptr;
pub fn bad_call(cb: fn(i32) -> i32) -> i32 {
    let a: i32 = cb(1, 2);
    let b: i32 = cb("nope");
    return a + b;
}
"#;
        let (_, rep) = compile_and_check(bad_fp, "bad_fnptr.rts");
        assert_eq!(rep.status, "error");
        let e301 = rep
            .diagnostics
            .iter()
            .filter(|d| d.error_code == "RTS-E0301")
            .count();
        assert!(
            e301 >= 2,
            "Expected >=2 RTS-E0301 fnptr call errors, got:\n{}",
            rep.to_human_terminal()
        );
    }

    #[test]
    fn test_96_fase3_threads_and_atomics_lock_free_stress() {
        let src = r#"
module fase3.threads_atomics;

pub struct SharedCounters {
    pub count32: AtomicU32,
    pub count64: AtomicU64,
    pub started: AtomicBool,
}

pub fn atomic_worker(raw: *mut u8) {
    let st: *mut SharedCounters = (raw as *mut SharedCounters);
    st->started.store(true);
    let mut i: u32 = 0;
    while i < 10000 {
        let _p32: u32 = st->count32.fetch_add(1);
        let _p64: u64 = st->count64.fetch_add(2);
        i = i + 1;
    }
    atomic::fence();
}

pub fn main() {
    let st: *mut SharedCounters = mem::alloc::<SharedCounters>(1);
    st->count32 = AtomicU32::new(0);
    st->count64 = AtomicU64::new(0);
    st->started = AtomicBool::new(false);

    let t1: ThreadHandle = thread::spawn(atomic_worker, (st as *mut u8));
    let t2: ThreadHandle = thread::spawn(atomic_worker, (st as *mut u8));
    let t3: ThreadHandle = thread::spawn(atomic_worker, (st as *mut u8));
    let t4: ThreadHandle = thread::spawn(atomic_worker, (st as *mut u8));

    let j1: bool = t1.join();
    let j2: bool = t2.join();
    let j3: bool = thread::join(t3);
    let j4: bool = thread::join(t4);

    let total32: u32 = st->count32.load();
    let total64: u64 = st->count64.load();
    let cas_ok: bool = st->count32.compare_exchange(40000, 42000);
    let after_cas: u32 = st->count32.load();
    let prev_bool: bool = st->started.swap(false);
    let cpus: u32 = thread::hardware_concurrency();
    let tid: u64 = thread::current_id();

    if j1 && j2 && j3 && j4 && total32 == 40000 && total64 == 80000 && cas_ok && after_cas == 42000 && prev_bool && !st->started.load() && cpus >= 1 && tid != 0 {
        io::println("THREADS_ATOMICS_OK");
    }
    mem::free(st);
}
"#;
        let (c99, stdout_opt) = compile_c99_and_run(src, "t96_threads_atomics");
        assert!(c99.contains("rts_thread_spawn("));
        assert!(c99.contains("rts_atomic_u32_fetch_add("));
        assert!(c99.contains("rts_atomic_u64_fetch_add("));
        if let Some(out) = stdout_opt {
            assert!(
                out.contains("THREADS_ATOMICS_OK"),
                "Unexpected stdout:\n{}",
                out
            );
        }

        // Bare-metal guard: Atomics allowed, thread/Mutex/Condvar blocked with RTS-E0801
        let bm_atomics_ok = r#"
module bm.atomics;
@kernel_entry
@sealed_sig
pub fn kernel_main() {
    let a: AtomicU32 = AtomicU32::new(1);
    let _v: u32 = a.fetch_add(1);
    atomic::fence();
}
"#;
        let (_, ok_rep) = compile_and_check_baremetal(bm_atomics_ok, "bm_atomics.rts");
        assert_eq!(
            ok_rep.status,
            "ok",
            "Atomics should be allowed in bare-metal:\n{}",
            ok_rep.to_human_terminal()
        );

        let bm_threads_bad = r#"
module bm.threads_bad;
@kernel_entry
@sealed_sig
pub fn kernel_main() {
    let _m: Mutex = Mutex::new();
    let _cv: Condvar = Condvar::new();
    let _c: u32 = thread::hardware_concurrency();
}
"#;
        let (_, bad_rep) = compile_and_check_baremetal(bm_threads_bad, "bm_threads_bad.rts");
        assert_eq!(bad_rep.status, "error");
        let e801 = bad_rep
            .diagnostics
            .iter()
            .filter(|d| d.error_code == "RTS-E0801")
            .count();
        assert!(
            e801 >= 3,
            "Expected >=3 RTS-E0801 errors for Mutex/Condvar/thread in bare-metal, got:\n{}",
            bad_rep.to_human_terminal()
        );
    }

    #[test]
    fn test_97_fase3_mutex_and_condvar_producer_consumer() {
        let src = r#"
module fase3.mutex_condvar;

pub struct WorkQueue {
    pub lock: Mutex,
    pub cv: Condvar,
    pub ready: bool,
    pub done: bool,
    pub items: Vec<i32>,
    pub sum: i32,
}

pub fn consumer_worker(raw: *mut u8) {
    let q: *mut WorkQueue = (raw as *mut WorkQueue);
    q->lock.lock();
    while !q->ready {
        q->cv.wait(&mut q->lock);
    }
    let mut i: usize = 0;
    let mut acc: i32 = 0;
    while i < q->items.len() {
        acc = acc + q->items[i];
        i = i + 1;
    }
    q->sum = acc;
    q->done = true;
    q->cv.notify_all();
    q->lock.unlock();
}

pub fn main() {
    let q: *mut WorkQueue = mem::alloc::<WorkQueue>(1);
    q->lock = Mutex::new();
    q->cv = Condvar::new();
    q->ready = false;
    q->done = false;
    q->items = Vec::new();
    q->sum = 0;

    let worker: ThreadHandle = thread::spawn(consumer_worker, (q as *mut u8));

    // Give worker a moment to enter cv.wait, then produce items under the mutex
    thread::sleep_ms(10);
    q->lock.lock();
    q->items.push(10);
    q->items.push(20);
    q->items.push(30);
    q->items.push(40);
    q->ready = true;
    q->cv.notify_one();
    while !q->done {
        q->cv.wait(&mut q->lock);
    }
    let final_sum: i32 = q->sum;
    q->lock.unlock();

    let joined: bool = worker.join();
    q->items.free();
    q->cv.destroy();
    q->lock.destroy();
    mem::free(q);

    if joined && final_sum == 100 {
        io::println("MUTEX_CONDVAR_OK");
    }
}
"#;
        let (c99, stdout_opt) = compile_c99_and_run(src, "t97_mutex_cv");
        assert!(c99.contains("rts_mutex_lock("));
        assert!(c99.contains("rts_condvar_wait("));
        assert!(c99.contains("rts_condvar_notify_one("));
        if let Some(out) = stdout_opt {
            assert!(
                out.contains("MUTEX_CONDVAR_OK"),
                "Unexpected stdout:\n{}",
                out
            );
        }
    }

    #[test]
    fn test_98_wasm_browser_wgsl_and_web_sdk_zero_copy() {
        let src = r#"
module web.image_filters;

@gpu_kernel
pub fn sharpen_3x3(
    src: cap ReadSlice<u32>,
    dst: cap MutSlice<u32>,
    width: i32,
    height: i32,
    strength: f32
) {
    let w: u32 = width as u32;
    let h: u32 = height as u32;
    for y in 1..(h - 1) {
        for x in 1..(w - 1) {
            let idx: u32 = y * w + x;
            let p_c: u32 = src[idx];
            dst[idx] = p_c;
        }
    }
}
"#;
        let (module_opt, report) = compile_and_check(src, "test_98_web_kernel.rts");
        assert_eq!(
            report.status,
            "ok",
            "Kernel web deveria validar sem erros: {}",
            report.to_human_terminal()
        );
        let module = module_opt.expect("AST valida");

        // 1. --target=wasm-browser: binario puro sem WASI imports + Zero-Copy Arena
        let wasm = codegen_wasi::WasiCodegen::emit_wasm_browser_binary(&module);
        assert_eq!(&wasm[0..4], &codegen_wasi::WASM_MAGIC);
        assert_eq!(&wasm[4..8], &codegen_wasi::WASM_VERSION_1);
        let wat = codegen_wasi::WasiCodegen::emit_wat_browser(&module);
        assert!(!wat.contains("wasi_snapshot_preview1"));
        assert!(wat.contains("(export \"memory\")"));
        assert!(wat.contains("(export \"rts_alloc\")"));
        assert!(wat.contains("(export \"rts_arena_reset\")"));
        assert!(wat.contains("(export \"sharpen_3x3\")"));

        // 2. --target=wgsl: mesmo kernel gera Compute Shader WebGPU com RtsKernelParams
        let wgsl = codegen_gpu::GpuCodegen::emit_wgsl(&module);
        assert!(wgsl.contains("@compute @workgroup_size(64, 1, 1)"));
        assert!(wgsl.contains("struct RtsKernelParams"));
        assert!(wgsl.contains("var<uniform> rts_params: RtsKernelParams"));
        assert!(wgsl.contains("rts_params.width"));

        // 3. --emit-web-sdk: wrapper Next.js/React com WebGPU + fallback Wasm Zero-Copy
        let sdk = codegen_ts_sdk::TsSdkCodegen::emit_web_sdk(&module, "sharpen");
        assert!(sdk.contains("RtsWasmZeroCopyRuntime"));
        assert!(sdk.contains("RtsWebGpuRuntime"));
        assert!(sdk.contains("loadRtsWebRuntime"));
        assert!(sdk.contains("this.exports.memory.buffer"));
    }

    #[test]
    fn test_99_gpu_kernel_2d_dispatch_coalescing_and_prelude_lets() {
        let src = r#"
module web.gpu_2d;

@gpu_kernel(dim = 2)
pub fn sharpen_2d(
    src: cap ReadSlice<u32>,
    dst: cap MutSlice<u32>,
    width: i32,
    height: i32
) {
    let w: u32 = width as u32;
    let h: u32 = height as u32;
    for y in 1..(h - 1) {
        let row: u32 = y * w;
        for x in 1..(w - 1) {
            let idx: u32 = row + x;
            let p_c: u32 = src[idx];
            dst[idx] = p_c;
        }
    }
}

@gpu_kernel(workgroup = [8, 8])
pub fn copy_custom_wg(
    src: cap ReadSlice<u32>,
    dst: cap MutSlice<u32>,
    width: i32,
    height: i32
) {
    let w: u32 = width as u32;
    let h: u32 = height as u32;
    for y in 0..h {
        for x in 0..w {
            let idx: u32 = y * w + x;
            dst[idx] = src[idx];
        }
    }
}

@gpu_kernel
pub fn step_particles(
    src: cap ReadSlice<u32>,
    dst: cap MutSlice<u32>,
    count: i32
) {
    let n: u32 = count as u32;
    for i in 0..n {
        dst[i] = src[i];
    }
}
"#;
        let (module_opt, report) = compile_and_check(src, "test_99_gpu_2d.rts");
        assert_eq!(
            report.status,
            "ok",
            "Kernels 2D/1D deveriam validar sem erros: {}",
            report.to_human_terminal()
        );
        let module = module_opt.expect("AST valida");

        // 1. WGSL: @workgroup_size(16, 16, 1), coalescencia (x -> global_id.x, y -> global_id.y),
        //    e hoisting de `let row = y * w;` apos o bounds check
        let wgsl = codegen_gpu::GpuCodegen::emit_wgsl(&module);
        assert!(
            wgsl.contains("@compute @workgroup_size(16, 16, 1)\nfn sharpen_2d("),
            "Esperava @workgroup_size(16, 16, 1) em sharpen_2d:\n{}",
            wgsl
        );
        assert!(
            wgsl.contains("@compute @workgroup_size(8, 8, 1)\nfn copy_custom_wg("),
            "Esperava @workgroup_size(8, 8, 1) em copy_custom_wg:\n{}",
            wgsl
        );
        assert!(
            wgsl.contains("@compute @workgroup_size(64, 1, 1)\nfn step_particles("),
            "Kernel 1D existente deve manter @workgroup_size(64, 1, 1):\n{}",
            wgsl
        );

        // Nenhum loop `for (` deve restar nos kernels 2D promovidos
        assert!(
            !wgsl.contains("for ("),
            "Ambos os loops for y e for x deveriam ser eliminados no dispatch 2D:\n{}",
            wgsl
        );

        // Verifica coalescencia (x -> global_id.x, y -> global_id.y) e ordem do `let row`
        let guard = "if (x >= u32((w - 1)) || y >= u32((h - 1))) {\n        return;\n    }";
        assert!(
            wgsl.contains("let x: u32 = global_id.x + u32(1);"),
            "Loop interno x deve mapear para global_id.x:\n{}",
            wgsl
        );
        assert!(
            wgsl.contains("let y: u32 = global_id.y + u32(1);"),
            "Loop externo y deve mapear para global_id.y:\n{}",
            wgsl
        );
        let guard_pos = wgsl
            .find(guard)
            .expect("Bounds check combinado 2D nao encontrado no WGSL");
        let row_pos = wgsl
            .find("var row: u32 = (y * w);")
            .expect("Declaracao pura `row` entre for y e for x nao foi preservada");
        assert!(
            row_pos > guard_pos,
            "`var row: u32 = (y * w);` deve ser emitida apos o bounds check:\n{}",
            wgsl
        );

        // Verifica start == 0 sem soma redundante em copy_custom_wg
        assert!(wgsl.contains("let x: u32 = global_id.x;"));
        assert!(wgsl.contains("let y: u32 = global_id.y;"));

        // 2. SPIR-V LocalSize sincronizado com o workgroup
        let spvasm = codegen_gpu::GpuCodegen::emit_spirv_asm(&module);
        assert!(spvasm.contains("OpExecutionMode %sharpen_2d LocalSize 16 16 1"));
        assert!(spvasm.contains("OpExecutionMode %copy_custom_wg LocalSize 8 8 1"));
        assert!(spvasm.contains("OpExecutionMode %step_particles LocalSize 64 1 1"));

        // 3. Host TS SDK sincronizado com metadados explicitos 1D vs 2D
        let sdk = codegen_ts_sdk::TsSdkCodegen::emit_web_sdk(&module, "gpu_2d");
        assert!(sdk.contains("sharpen_2d: { name: 'sharpen_2d', dim: 2, workgroupSize: [16, 16, 1] as const }"));
        assert!(sdk.contains("copy_custom_wg: { name: 'copy_custom_wg', dim: 2, workgroupSize: [8, 8, 1] as const }"));
        assert!(sdk.contains("step_particles: { name: 'step_particles', dim: 1, workgroupSize: [64, 1, 1] as const }"));
        assert!(sdk.contains("dispatch_sharpen_2d(pass: GPUComputePassEncoder, width: number, height: number): void"));
        assert!(sdk.contains("Math.ceil(width / 16),\n      Math.ceil(height / 16),\n      1"));
        assert!(sdk.contains("dispatch_step_particles(pass: GPUComputePassEncoder, count: number): void"));
        assert!(sdk.contains("pass.dispatchWorkgroups(Math.ceil(count / 64), 1, 1);"));
    }
}
