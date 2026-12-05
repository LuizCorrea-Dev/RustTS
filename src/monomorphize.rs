use crate::ast::*;
use std::collections::{HashMap, HashSet};

/// Fase 1 Self-Hosting: Pass de Monomorfização Simples para `struct<T>`, `enum<T>` e `fn<T>`.
/// Executa antes da análise semântica e geração de código, gerando especializações concretas
/// determinísticas (ex: `Pair<u32, StrView>` -> `Pair__u32__StrView`, `identity::<i32>` -> `identity__i32`).
pub fn monomorphize_module(module: &mut Module) {
    let mut struct_templates: HashMap<String, StructDecl> = HashMap::new();
    let mut enum_templates: HashMap<String, EnumDecl> = HashMap::new();
    let mut fn_templates: HashMap<String, FnDecl> = HashMap::new();

    for item in &module.items {
        match item {
            Item::Struct(s) if !s.type_params.is_empty() => {
                struct_templates.insert(s.name.clone(), s.clone());
            }
            Item::Enum(e) if !e.type_params.is_empty() => {
                enum_templates.insert(e.name.clone(), e.clone());
            }
            Item::Function(f) if !f.type_params.is_empty() => {
                fn_templates.insert(f.name.clone(), f.clone());
            }
            _ => {}
        }
    }

    // Fast path: zero overhead quando o módulo não declara templates genéricos
    if struct_templates.is_empty() && enum_templates.is_empty() && fn_templates.is_empty() {
        return;
    }

    let mut mono = Monomorphizer {
        struct_templates,
        enum_templates,
        fn_templates,
        emitted_names: HashSet::new(),
        emitted_structs: Vec::new(),
        emitted_enums: Vec::new(),
        emitted_fns: Vec::new(),
        pending_fns: Vec::new(),
    };

    // Mantém apenas itens não-genéricos (templates são substituídos pelas especializações)
    let mut concrete_items: Vec<Item> = Vec::with_capacity(module.items.len());
    for item in module.items.drain(..) {
        match &item {
            Item::Struct(s) if !s.type_params.is_empty() => continue,
            Item::Enum(e) if !e.type_params.is_empty() => continue,
            Item::Function(f) if !f.type_params.is_empty() => continue,
            _ => concrete_items.push(item),
        }
    }

    // Revisa todos os itens concretos existentes
    for item in &mut concrete_items {
        mono.rewrite_item(item);
    }

    // Drena fila de funções especializadas (monomorfização transitiva)
    while let Some(mut spec_fn) = mono.pending_fns.pop() {
        mono.rewrite_fn(&mut spec_fn);
        mono.emitted_fns.push(spec_fn);
    }

    // Insere especializações em ordem determinística antes das funções concretas
    let mut final_items: Vec<Item> = Vec::with_capacity(
        concrete_items.len()
            + mono.emitted_enums.len()
            + mono.emitted_structs.len()
            + mono.emitted_fns.len(),
    );
    for e in mono.emitted_enums {
        final_items.push(Item::Enum(e));
    }
    for s in mono.emitted_structs {
        final_items.push(Item::Struct(s));
    }
    for f in mono.emitted_fns {
        final_items.push(Item::Function(f));
    }
    final_items.extend(concrete_items);
    module.items = final_items;
}

struct Monomorphizer {
    struct_templates: HashMap<String, StructDecl>,
    enum_templates: HashMap<String, EnumDecl>,
    fn_templates: HashMap<String, FnDecl>,
    emitted_names: HashSet<String>,
    emitted_structs: Vec<StructDecl>,
    emitted_enums: Vec<EnumDecl>,
    emitted_fns: Vec<FnDecl>,
    pending_fns: Vec<FnDecl>,
}

impl Monomorphizer {
    fn mangle_type(ty: &TypeExpr) -> String {
        match ty {
            TypeExpr::Primitive(p) => TypeExpr::Primitive(p.clone()).to_string(),
            TypeExpr::Math(m) => TypeExpr::Math(m.clone()).to_string(),
            TypeExpr::Array(inner, len) => format!("Arr{}_{}", len, Self::mangle_type(inner)),
            TypeExpr::Option(inner) => format!("Opt_{}", Self::mangle_type(inner)),
            TypeExpr::Result(ok, err) => {
                format!("Res_{}_{}", Self::mangle_type(ok), Self::mangle_type(err))
            }
            TypeExpr::Handle(inner) => format!("Hdl_{}", Self::mangle_type(inner)),
            TypeExpr::RawPtr { is_mut, inner } => {
                if *is_mut {
                    format!("MutPtr_{}", Self::mangle_type(inner))
                } else {
                    format!("Ptr_{}", Self::mangle_type(inner))
                }
            }
            TypeExpr::FnPtr {
                params,
                return_type,
            } => {
                let ps: Vec<String> = params.iter().map(Self::mangle_type).collect();
                let rt = return_type
                    .as_deref()
                    .map(Self::mangle_type)
                    .unwrap_or_else(|| "void".to_string());
                format!("Fn_{}__{}", ps.join("_"), rt)
            }
            TypeExpr::Capability(cap) => cap
                .to_string()
                .replace(|c: char| !c.is_alphanumeric(), "_"),
            TypeExpr::Named { name, generics } => {
                if generics.is_empty() {
                    name.clone()
                } else {
                    let parts: Vec<String> = generics.iter().map(Self::mangle_type).collect();
                    format!("{}__{}", name, parts.join("__"))
                }
            }
        }
    }

    fn mangle_instance(base: &str, type_args: &[TypeExpr]) -> String {
        let parts: Vec<String> = type_args.iter().map(Self::mangle_type).collect();
        format!("{}__{}", base, parts.join("__"))
    }

    fn ensure_struct(&mut self, name: &str, type_args: &[TypeExpr]) -> Option<String> {
        let tmpl = self.struct_templates.get(name)?.clone();
        if tmpl.type_params.len() != type_args.len() {
            return None;
        }
        let concrete_args: Vec<TypeExpr> = type_args
            .iter()
            .map(|t| self.rewrite_type_expr(t))
            .collect();
        let mangled = Self::mangle_instance(name, &concrete_args);
        if self.emitted_names.insert(mangled.clone()) {
            let subst: HashMap<String, TypeExpr> = tmpl
                .type_params
                .iter()
                .cloned()
                .zip(concrete_args.into_iter())
                .collect();
            let mut spec = tmpl;
            spec.name = mangled.clone();
            spec.type_params.clear();
            for f in &mut spec.fields {
                let sub = substitute_type(&f.ty, &subst);
                f.ty = self.rewrite_type_expr(&sub);
            }
            self.emitted_structs.push(spec);
        }
        Some(mangled)
    }

    fn ensure_enum(&mut self, name: &str, type_args: &[TypeExpr]) -> Option<String> {
        let tmpl = self.enum_templates.get(name)?.clone();
        if tmpl.type_params.len() != type_args.len() {
            return None;
        }
        let concrete_args: Vec<TypeExpr> = type_args
            .iter()
            .map(|t| self.rewrite_type_expr(t))
            .collect();
        let mangled = Self::mangle_instance(name, &concrete_args);
        if self.emitted_names.insert(mangled.clone()) {
            let subst: HashMap<String, TypeExpr> = tmpl
                .type_params
                .iter()
                .cloned()
                .zip(concrete_args.into_iter())
                .collect();
            let mut spec = tmpl;
            spec.name = mangled.clone();
            spec.type_params.clear();
            for v in &mut spec.variants {
                if let Some(p) = &v.payload {
                    let sub = substitute_type(p, &subst);
                    v.payload = Some(self.rewrite_type_expr(&sub));
                }
            }
            self.emitted_enums.push(spec);
        }
        Some(mangled)
    }

    fn ensure_fn(&mut self, name: &str, type_args: &[TypeExpr]) -> Option<String> {
        let tmpl = self.fn_templates.get(name)?.clone();
        if tmpl.type_params.len() != type_args.len() {
            return None;
        }
        let concrete_args: Vec<TypeExpr> = type_args
            .iter()
            .map(|t| self.rewrite_type_expr(t))
            .collect();
        let mangled = Self::mangle_instance(name, &concrete_args);
        if self.emitted_names.insert(mangled.clone()) {
            let subst: HashMap<String, TypeExpr> = tmpl
                .type_params
                .iter()
                .cloned()
                .zip(concrete_args.into_iter())
                .collect();
            let mut spec = tmpl;
            spec.name = mangled.clone();
            spec.type_params.clear();
            for p in &mut spec.params {
                p.ty = substitute_type(&p.ty, &subst);
                if let Some(cap) = &mut p.capability {
                    if let Some(CapGenericArg::ElementType(inner)) = &mut cap.generic_arg {
                        **inner = substitute_type(inner, &subst);
                    } else if let Some(CapGenericArg::TypeName(tn)) = &cap.generic_arg {
                        if let Some(rep) = subst.get(tn) {
                            cap.generic_arg = Some(CapGenericArg::ElementType(Box::new(rep.clone())));
                        }
                    }
                }
            }
            if let Some(rt) = &mut spec.return_type {
                *rt = substitute_type(rt, &subst);
            }
            for s in &mut spec.body {
                substitute_stmt(s, &subst);
            }
            self.pending_fns.push(spec);
        }
        Some(mangled)
    }

    fn rewrite_type_expr(&mut self, ty: &TypeExpr) -> TypeExpr {
        match ty {
            TypeExpr::Named { name, generics } if !generics.is_empty() => {
                if name == "Vec" {
                    let rewritten: Vec<TypeExpr> = generics
                        .iter()
                        .map(|g| self.rewrite_type_expr(g))
                        .collect();
                    return TypeExpr::Named {
                        name: name.clone(),
                        generics: rewritten,
                    };
                }
                if let Some(mangled) = self.ensure_struct(name, generics) {
                    return TypeExpr::Named {
                        name: mangled,
                        generics: vec![],
                    };
                }
                if let Some(mangled) = self.ensure_enum(name, generics) {
                    return TypeExpr::Named {
                        name: mangled,
                        generics: vec![],
                    };
                }
                let rewritten: Vec<TypeExpr> = generics
                    .iter()
                    .map(|g| self.rewrite_type_expr(g))
                    .collect();
                TypeExpr::Named {
                    name: name.clone(),
                    generics: rewritten,
                }
            }
            TypeExpr::Array(inner, len) => {
                TypeExpr::Array(Box::new(self.rewrite_type_expr(inner)), *len)
            }
            TypeExpr::Option(inner) => TypeExpr::Option(Box::new(self.rewrite_type_expr(inner))),
            TypeExpr::Result(ok, err) => TypeExpr::Result(
                Box::new(self.rewrite_type_expr(ok)),
                Box::new(self.rewrite_type_expr(err)),
            ),
            TypeExpr::Handle(inner) => TypeExpr::Handle(Box::new(self.rewrite_type_expr(inner))),
            TypeExpr::RawPtr { is_mut, inner } => TypeExpr::RawPtr {
                is_mut: *is_mut,
                inner: Box::new(self.rewrite_type_expr(inner)),
            },
            TypeExpr::FnPtr {
                params,
                return_type,
            } => TypeExpr::FnPtr {
                params: params.iter().map(|p| self.rewrite_type_expr(p)).collect(),
                return_type: return_type
                    .as_deref()
                    .map(|r| Box::new(self.rewrite_type_expr(r))),
            },
            TypeExpr::Capability(cap) => {
                let mut c = cap.clone();
                if let Some(CapGenericArg::ElementType(inner)) = &mut c.generic_arg {
                    **inner = self.rewrite_type_expr(inner);
                }
                TypeExpr::Capability(c)
            }
            other => other.clone(),
        }
    }

    fn rewrite_item(&mut self, item: &mut Item) {
        match item {
            Item::Const(c) => {
                c.ty = self.rewrite_type_expr(&c.ty);
                let mut locals = HashMap::new();
                self.rewrite_expr(&mut c.value, &mut locals, Some(&c.ty));
            }
            Item::Struct(s) => {
                for f in &mut s.fields {
                    f.ty = self.rewrite_type_expr(&f.ty);
                }
            }
            Item::Enum(e) => {
                for v in &mut e.variants {
                    if let Some(p) = &mut v.payload {
                        *p = self.rewrite_type_expr(p);
                    }
                }
            }
            Item::Function(f) => self.rewrite_fn(f),
            Item::ExternFn(ef) => {
                for p in &mut ef.params {
                    p.ty = self.rewrite_type_expr(&p.ty);
                }
                if let Some(rt) = &mut ef.return_type {
                    *rt = self.rewrite_type_expr(rt);
                }
            }
        }
    }

    fn rewrite_fn(&mut self, f: &mut FnDecl) {
        let mut locals: HashMap<String, TypeExpr> = HashMap::new();
        for p in &mut f.params {
            let orig_ty = p.ty.clone();
            p.ty = self.rewrite_type_expr(&p.ty);
            if let Some(cap) = &mut p.capability {
                if let Some(CapGenericArg::ElementType(inner)) = &mut cap.generic_arg {
                    **inner = self.rewrite_type_expr(inner);
                }
            }
            locals.insert(p.name.clone(), orig_ty);
        }
        let orig_ret = f.return_type.clone();
        if let Some(rt) = &mut f.return_type {
            *rt = self.rewrite_type_expr(rt);
        }
        for s in &mut f.body {
            self.rewrite_stmt(s, &mut locals, orig_ret.as_ref());
        }
    }

    fn rewrite_stmt(
        &mut self,
        stmt: &mut Stmt,
        locals: &mut HashMap<String, TypeExpr>,
        fn_ret: Option<&TypeExpr>,
    ) {
        match stmt {
            Stmt::Let {
                name, ty, value, ..
            } => {
                let expected = ty.clone();
                if let Some(t) = ty {
                    *t = self.rewrite_type_expr(t);
                }
                self.rewrite_expr(value, locals, expected.as_ref());
                if let Some(exp) = expected {
                    locals.insert(name.clone(), exp);
                } else if let Some(inferred) = infer_simple_expr_type(value, locals) {
                    locals.insert(name.clone(), inferred);
                }
            }
            Stmt::Assign { target, value, .. } => {
                self.rewrite_expr(target, locals, None);
                self.rewrite_expr(value, locals, None);
            }
            Stmt::If {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                self.rewrite_expr(condition, locals, None);
                let mut then_locals = locals.clone();
                for s in then_branch {
                    self.rewrite_stmt(s, &mut then_locals, fn_ret);
                }
                if let Some(eb) = else_branch {
                    let mut else_locals = locals.clone();
                    for s in eb {
                        self.rewrite_stmt(s, &mut else_locals, fn_ret);
                    }
                }
            }
            Stmt::Match { expr, arms, .. } => {
                self.rewrite_expr(expr, locals, None);
                for arm in arms {
                    let mut arm_locals = locals.clone();
                    for s in &mut arm.body {
                        self.rewrite_stmt(s, &mut arm_locals, fn_ret);
                    }
                }
            }
            Stmt::ForRange {
                iterator,
                start,
                end,
                body,
                ..
            } => {
                self.rewrite_expr(start, locals, None);
                self.rewrite_expr(end, locals, None);
                let mut body_locals = locals.clone();
                body_locals.insert(iterator.clone(), TypeExpr::Primitive(PrimitiveType::Usize));
                for s in body {
                    self.rewrite_stmt(s, &mut body_locals, fn_ret);
                }
            }
            Stmt::While {
                condition, body, ..
            } => {
                self.rewrite_expr(condition, locals, None);
                let mut body_locals = locals.clone();
                for s in body {
                    self.rewrite_stmt(s, &mut body_locals, fn_ret);
                }
            }
            Stmt::Return { value: Some(v), .. } => {
                self.rewrite_expr(v, locals, fn_ret);
            }
            Stmt::ExprStmt { expr, .. } => {
                self.rewrite_expr(expr, locals, None);
            }
            Stmt::Return { value: None, .. } | Stmt::Break { .. } | Stmt::Continue { .. } => {}
        }
    }

    fn rewrite_expr(
        &mut self,
        expr: &mut Expr,
        locals: &mut HashMap<String, TypeExpr>,
        expected_ty: Option<&TypeExpr>,
    ) {
        match expr {
            Expr::StructInit {
                struct_name,
                type_args,
                fields,
                ..
            } => {
                // Se `Pair { ... }` veio sem turbofish, herda os type_args do tipo esperado (`let p: Pair<u32, f32> = Pair { ... }`)
                if type_args.is_empty() && self.struct_templates.contains_key(struct_name) {
                    if let Some(TypeExpr::Named { name, generics }) = expected_ty {
                        if name == struct_name && !generics.is_empty() {
                            *type_args = generics.clone();
                        }
                    }
                }
                if !type_args.is_empty() {
                    if let Some(mangled) = self.ensure_struct(struct_name, type_args) {
                        *struct_name = mangled;
                        type_args.clear();
                    }
                }
                for (_, val) in fields {
                    self.rewrite_expr(val, locals, None);
                }
            }
            Expr::StaticCall {
                namespace,
                func,
                type_args,
                args,
                ..
            } => {
                for a in args.iter_mut() {
                    self.rewrite_expr(a, locals, None);
                }
                // Construtor de enum genérico com payload: `Boxed::<i32>::Val(42)`
                if self.enum_templates.contains_key(namespace) {
                    if type_args.is_empty() {
                        if let Some(TypeExpr::Named { name, generics }) = expected_ty {
                            if name == namespace && !generics.is_empty() {
                                *type_args = generics.clone();
                            }
                        }
                    }
                    if !type_args.is_empty() {
                        if let Some(mangled) = self.ensure_enum(namespace, type_args) {
                            *namespace = mangled;
                            type_args.clear();
                        }
                    }
                    return;
                }
                // Chamada a função genérica: `identity::<i32>(42)` ou inferida `identity(42)`
                if namespace == "self" && self.fn_templates.contains_key(func) {
                    let resolved_args: Option<Vec<TypeExpr>> = if !type_args.is_empty() {
                        Some(type_args.clone())
                    } else {
                        self.infer_fn_type_args(func, args, locals)
                    };
                    if let Some(t_args) = resolved_args {
                        if let Some(mangled) = self.ensure_fn(func, &t_args) {
                            *func = mangled;
                            type_args.clear();
                        }
                    }
                }
            }
            Expr::MethodCall { receiver, args, .. } => {
                self.rewrite_expr(receiver, locals, None);
                for a in args {
                    self.rewrite_expr(a, locals, None);
                }
            }
            Expr::FieldAccess { receiver, .. } => self.rewrite_expr(receiver, locals, None),
            Expr::Index {
                receiver, index, ..
            } => {
                self.rewrite_expr(receiver, locals, None);
                self.rewrite_expr(index, locals, None);
            }
            Expr::Unary { expr: inner, .. }
            | Expr::TryOp { expr: inner, .. }
            | Expr::ErrorMapClosure { body: inner, .. } => {
                self.rewrite_expr(inner, locals, None);
            }
            Expr::Cast {
                expr: inner,
                target_type,
                ..
            } => {
                self.rewrite_expr(inner, locals, None);
                *target_type = self.rewrite_type_expr(target_type);
            }
            Expr::Binary { left, right, .. } => {
                self.rewrite_expr(left, locals, None);
                self.rewrite_expr(right, locals, None);
            }
            Expr::EnumConstructor {
                enum_name, payload, ..
            } => {
                if let Some(p) = payload {
                    self.rewrite_expr(p, locals, None);
                }
                if let Some(en) = enum_name {
                    if self.enum_templates.contains_key(en) {
                        if let Some(TypeExpr::Named { name, generics }) = expected_ty {
                            if name == en && !generics.is_empty() {
                                if let Some(mangled) = self.ensure_enum(en, generics) {
                                    *en = mangled;
                                }
                            }
                        }
                    }
                }
            }
            Expr::ArrayLit { elements, .. } => {
                for el in elements {
                    self.rewrite_expr(el, locals, None);
                }
            }
            Expr::IfExpr {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                self.rewrite_expr(cond, locals, None);
                self.rewrite_expr(then_branch, locals, expected_ty);
                self.rewrite_expr(else_branch, locals, expected_ty);
            }
            Expr::IntLit(_, _)
            | Expr::FloatLit(_, _)
            | Expr::BoolLit(_, _)
            | Expr::StringLit(_, _)
            | Expr::NullLit(_)
            | Expr::Ident(_, _) => {}
        }
    }

    fn infer_fn_type_args(
        &self,
        fn_name: &str,
        args: &[Expr],
        locals: &HashMap<String, TypeExpr>,
    ) -> Option<Vec<TypeExpr>> {
        let tmpl = self.fn_templates.get(fn_name)?;
        let param_set: HashSet<&str> = tmpl.type_params.iter().map(|s| s.as_str()).collect();
        let mut inferred: HashMap<String, TypeExpr> = HashMap::new();
        for (p, a) in tmpl.params.iter().zip(args.iter()) {
            if let Some(actual_ty) = infer_simple_expr_type(a, locals) {
                unify_type_pattern(&p.ty, &actual_ty, &param_set, &mut inferred);
            }
        }
        let mut out = Vec::with_capacity(tmpl.type_params.len());
        for tp in &tmpl.type_params {
            out.push(inferred.get(tp)?.clone());
        }
        Some(out)
    }
}

fn unify_type_pattern(
    pattern: &TypeExpr,
    actual: &TypeExpr,
    type_params: &HashSet<&str>,
    out: &mut HashMap<String, TypeExpr>,
) {
    match (pattern, actual) {
        (TypeExpr::Named { name, generics }, _)
            if generics.is_empty() && type_params.contains(name.as_str()) =>
        {
            out.entry(name.clone()).or_insert_with(|| actual.clone());
        }
        (
            TypeExpr::Named {
                name: n1,
                generics: g1,
            },
            TypeExpr::Named {
                name: n2,
                generics: g2,
            },
        ) if n1 == n2 && g1.len() == g2.len() => {
            for (p, a) in g1.iter().zip(g2.iter()) {
                unify_type_pattern(p, a, type_params, out);
            }
        }
        (TypeExpr::Option(p), TypeExpr::Option(a)) | (TypeExpr::Handle(p), TypeExpr::Handle(a)) => {
            unify_type_pattern(p, a, type_params, out);
        }
        (TypeExpr::Result(p1, p2), TypeExpr::Result(a1, a2)) => {
            unify_type_pattern(p1, a1, type_params, out);
            unify_type_pattern(p2, a2, type_params, out);
        }
        (TypeExpr::Array(p, _), TypeExpr::Array(a, _)) => {
            unify_type_pattern(p, a, type_params, out);
        }
        (TypeExpr::RawPtr { inner: p, .. }, TypeExpr::RawPtr { inner: a, .. }) => {
            unify_type_pattern(p, a, type_params, out);
        }
        (
            TypeExpr::FnPtr {
                params: p1,
                return_type: r1,
            },
            TypeExpr::FnPtr {
                params: p2,
                return_type: r2,
            },
        ) if p1.len() == p2.len() => {
            for (a, b) in p1.iter().zip(p2.iter()) {
                unify_type_pattern(a, b, type_params, out);
            }
            if let (Some(ra), Some(rb)) = (r1, r2) {
                unify_type_pattern(ra, rb, type_params, out);
            }
        }
        _ => {}
    }
}

fn infer_simple_expr_type(expr: &Expr, locals: &HashMap<String, TypeExpr>) -> Option<TypeExpr> {
    match expr {
        Expr::IntLit(_, _) => Some(TypeExpr::Primitive(PrimitiveType::I32)),
        Expr::FloatLit(_, _) => Some(TypeExpr::Primitive(PrimitiveType::F32)),
        Expr::BoolLit(_, _) => Some(TypeExpr::Primitive(PrimitiveType::Bool)),
        Expr::StringLit(_, _) => Some(TypeExpr::Primitive(PrimitiveType::Str)),
        Expr::Ident(n, _) => locals.get(n).cloned(),
        Expr::Cast { target_type, .. } => Some(target_type.clone()),
        Expr::StructInit {
            struct_name,
            type_args,
            ..
        } => Some(TypeExpr::Named {
            name: struct_name.clone(),
            generics: type_args.clone(),
        }),
        Expr::StaticCall {
            namespace,
            func: _,
            type_args,
            ..
        } => {
            if namespace == "String" {
                Some(TypeExpr::Primitive(PrimitiveType::String))
            } else if namespace == "StrView" {
                Some(TypeExpr::Primitive(PrimitiveType::StrView))
            } else if namespace == "Vec" && type_args.len() == 1 {
                Some(TypeExpr::Named {
                    name: "Vec".to_string(),
                    generics: type_args.clone(),
                })
            } else {
                None
            }
        }
        _ => None,
    }
}

fn substitute_type(ty: &TypeExpr, subst: &HashMap<String, TypeExpr>) -> TypeExpr {
    match ty {
        TypeExpr::Named { name, generics } => {
            if generics.is_empty() {
                if let Some(rep) = subst.get(name) {
                    return rep.clone();
                }
            }
            TypeExpr::Named {
                name: name.clone(),
                generics: generics.iter().map(|g| substitute_type(g, subst)).collect(),
            }
        }
        TypeExpr::Array(inner, len) => {
            TypeExpr::Array(Box::new(substitute_type(inner, subst)), *len)
        }
        TypeExpr::Option(inner) => TypeExpr::Option(Box::new(substitute_type(inner, subst))),
        TypeExpr::Result(ok, err) => TypeExpr::Result(
            Box::new(substitute_type(ok, subst)),
            Box::new(substitute_type(err, subst)),
        ),
        TypeExpr::Handle(inner) => TypeExpr::Handle(Box::new(substitute_type(inner, subst))),
        TypeExpr::RawPtr { is_mut, inner } => TypeExpr::RawPtr {
            is_mut: *is_mut,
            inner: Box::new(substitute_type(inner, subst)),
        },
        TypeExpr::FnPtr {
            params,
            return_type,
        } => TypeExpr::FnPtr {
            params: params.iter().map(|p| substitute_type(p, subst)).collect(),
            return_type: return_type
                .as_deref()
                .map(|r| Box::new(substitute_type(r, subst))),
        },
        TypeExpr::Capability(cap) => {
            let mut c = cap.clone();
            if let Some(CapGenericArg::ElementType(inner)) = &mut c.generic_arg {
                **inner = substitute_type(inner, subst);
            } else if let Some(CapGenericArg::TypeName(tn)) = &c.generic_arg {
                if let Some(rep) = subst.get(tn) {
                    c.generic_arg = Some(CapGenericArg::ElementType(Box::new(rep.clone())));
                }
            }
            TypeExpr::Capability(c)
        }
        other => other.clone(),
    }
}

fn substitute_stmt(stmt: &mut Stmt, subst: &HashMap<String, TypeExpr>) {
    match stmt {
        Stmt::Let { ty, value, .. } => {
            if let Some(t) = ty {
                *t = substitute_type(t, subst);
            }
            substitute_expr(value, subst);
        }
        Stmt::Assign { target, value, .. } => {
            substitute_expr(target, subst);
            substitute_expr(value, subst);
        }
        Stmt::If {
            condition,
            then_branch,
            else_branch,
            ..
        } => {
            substitute_expr(condition, subst);
            for s in then_branch {
                substitute_stmt(s, subst);
            }
            if let Some(eb) = else_branch {
                for s in eb {
                    substitute_stmt(s, subst);
                }
            }
        }
        Stmt::Match { expr, arms, .. } => {
            substitute_expr(expr, subst);
            for arm in arms {
                for s in &mut arm.body {
                    substitute_stmt(s, subst);
                }
            }
        }
        Stmt::ForRange {
            start, end, body, ..
        } => {
            substitute_expr(start, subst);
            substitute_expr(end, subst);
            for s in body {
                substitute_stmt(s, subst);
            }
        }
        Stmt::While {
            condition, body, ..
        } => {
            substitute_expr(condition, subst);
            for s in body {
                substitute_stmt(s, subst);
            }
        }
        Stmt::Return { value: Some(v), .. } => substitute_expr(v, subst),
        Stmt::ExprStmt { expr, .. } => substitute_expr(expr, subst),
        Stmt::Return { value: None, .. } | Stmt::Break { .. } | Stmt::Continue { .. } => {}
    }
}

fn substitute_expr(expr: &mut Expr, subst: &HashMap<String, TypeExpr>) {
    match expr {
        Expr::StructInit {
            type_args, fields, ..
        } => {
            for ta in type_args {
                *ta = substitute_type(ta, subst);
            }
            for (_, v) in fields {
                substitute_expr(v, subst);
            }
        }
        Expr::StaticCall {
            type_args, args, ..
        } => {
            for ta in type_args {
                *ta = substitute_type(ta, subst);
            }
            for a in args {
                substitute_expr(a, subst);
            }
        }
        Expr::MethodCall { receiver, args, .. } => {
            substitute_expr(receiver, subst);
            for a in args {
                substitute_expr(a, subst);
            }
        }
        Expr::FieldAccess { receiver, .. } => substitute_expr(receiver, subst),
        Expr::Index {
            receiver, index, ..
        } => {
            substitute_expr(receiver, subst);
            substitute_expr(index, subst);
        }
        Expr::Unary { expr: inner, .. }
        | Expr::TryOp { expr: inner, .. }
        | Expr::ErrorMapClosure { body: inner, .. } => substitute_expr(inner, subst),
        Expr::Cast {
            expr: inner,
            target_type,
            ..
        } => {
            substitute_expr(inner, subst);
            *target_type = substitute_type(target_type, subst);
        }
        Expr::Binary { left, right, .. } => {
            substitute_expr(left, subst);
            substitute_expr(right, subst);
        }
        Expr::EnumConstructor { payload: Some(p), .. } => substitute_expr(p, subst),
        Expr::ArrayLit { elements, .. } => {
            for el in elements {
                substitute_expr(el, subst);
            }
        }
        Expr::IfExpr {
            cond,
            then_branch,
            else_branch,
            ..
        } => {
            substitute_expr(cond, subst);
            substitute_expr(then_branch, subst);
            substitute_expr(else_branch, subst);
        }
        _ => {}
    }
}
