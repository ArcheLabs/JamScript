//! Checked scalar subset for the standalone JAM guest.
use jamscript_ir::{action_selector, ActionIr, AuthKind, ServiceIr, StateKind, TypeIr};
use std::collections::{BTreeMap, BTreeSet};
use swc_ecma_ast::*;

type Result<T> = std::result::Result<T, String>;

fn ident(expr: &Expr) -> Result<&str> {
    match expr {
        Expr::Ident(id) => Ok(&id.sym),
        _ => Err("expected a simple identifier".into()),
    }
}

fn call(expr: &Expr) -> Result<(&Expr, Vec<&Expr>)> {
    let Expr::Call(c) = expr else {
        return Err("expected a call".into());
    };
    let Callee::Expr(callee) = &c.callee else {
        return Err("invalid callee".into());
    };
    if c.type_args.is_some() || c.args.iter().any(|a| a.spread.is_some()) {
        return Err("generic and spread calls are unsupported".into());
    }
    Ok((callee, c.args.iter().map(|a| &*a.expr).collect()))
}

fn member(expr: &Expr) -> Result<(&str, &str)> {
    let Expr::Member(m) = expr else {
        return Err("expected a member".into());
    };
    let MemberProp::Ident(p) = &m.prop else {
        return Err("computed properties are unsupported".into());
    };
    Ok((ident(&m.obj)?, &p.sym))
}

// The existing parser supplies schema and type information, but leaves execute
// opaque. Reject extra declarations and inspect every executable expression.
fn properties(expr: &Expr) -> Result<BTreeMap<&str, &Prop>> {
    let Expr::Object(obj) = expr else {
        return Err("expected object literal".into());
    };
    let mut props = BTreeMap::new();
    for entry in &obj.props {
        let PropOrSpread::Prop(prop) = entry else {
            return Err("spread is unsupported".into());
        };
        let PropName::Ident(key) = (match &**prop {
            Prop::KeyValue(k) => &k.key,
            Prop::Method(m) => &m.key,
            _ => return Err("unsupported property".into()),
        }) else {
            return Err("expected identifier key".into());
        };
        if props.insert(key.sym.as_ref(), &**prop).is_some() {
            return Err(format!("duplicate property {}", key.sym));
        }
    }
    Ok(props)
}

fn value<'a>(props: &BTreeMap<&str, &'a Prop>, key: &str) -> Result<&'a Expr> {
    match props.get(key) {
        Some(Prop::KeyValue(k)) => Ok(&k.value),
        _ => Err(format!("expected {key}")),
    }
}

fn bodies<'a>(ast: &'a Module) -> Result<BTreeMap<String, &'a BlockStmt>> {
    let mut imports = BTreeSet::new();
    let mut bodies = BTreeMap::new();
    let mut names = BTreeSet::from(["ctx", "input", "state", "u64", "action", "publicAction"]);
    for item in &ast.body {
        let (var, exported) = match item {
            ModuleItem::ModuleDecl(ModuleDecl::Import(i))
                if i.src.value == "jam" && !i.type_only && i.with.is_none() =>
            {
                for spec in &i.specifiers {
                    let ImportSpecifier::Named(n) = spec else {
                        return Err("expected named imports".into());
                    };
                    if n.is_type_only
                        || n.imported.is_some()
                        || !imports.insert(n.local.sym.as_ref())
                    {
                        return Err("invalid import".into());
                    }
                }
                continue;
            }
            ModuleItem::Stmt(Stmt::Decl(Decl::Var(v))) => (v, false),
            ModuleItem::ModuleDecl(ModuleDecl::ExportDecl(ExportDecl {
                decl: Decl::Var(v),
                ..
            })) => (v, true),
            _ => {
                return Err(
                    "only jam imports, scalar states and exported actions are supported".into(),
                )
            }
        };
        if var.declare || var.kind != VarDeclKind::Const {
            return Err("expected const".into());
        }
        for d in &var.decls {
            let Pat::Ident(binding) = &d.name else {
                return Err("invalid binding".into());
            };
            let name = binding.id.sym.as_ref();
            if !names.insert(name) {
                return Err(format!("duplicate or reserved name {name}"));
            }
            let (func, args) = call(d.init.as_deref().ok_or("missing initializer")?)?;
            let [arg] = args.as_slice() else {
                return Err("expected one config argument".into());
            };
            let props = properties(arg)?;
            if !exported {
                if ident(func)? != "state"
                    || props.len() != 2
                    || ident(value(&props, "value")?)? != "u64"
                    || !matches!(value(&props, "schema")?, Expr::Lit(Lit::Str(_)))
                {
                    return Err("expected scalar u64 state".into());
                }
                continue;
            }
            let (auth, params) = call(value(&props, "auth")?)?;
            if ident(func)? != "action"
                || props.len() != 3
                || ident(auth)? != "publicAction"
                || !params.is_empty()
            {
                return Err("expected publicAction()".into());
            }
            let fields = properties(value(&props, "input")?)?;
            for k in fields.keys() {
                if ident(value(&fields, k)?)? != "u64" {
                    return Err("expected u64 field".into());
                }
            }
            let Some(Prop::Method(m)) = props.get("execute") else {
                return Err("expected execute method".into());
            };
            let f = &m.function;
            if f.is_async
                || f.is_generator
                || f.params.len() != 2
                || !f
                    .params
                    .iter()
                    .zip(["ctx", "input"])
                    .all(|(p, n)| matches!(&p.pat,Pat::Ident(i) if i.id.sym==n))
            {
                return Err("expected execute(ctx, input)".into());
            }
            bodies.insert(
                name.to_owned(),
                f.body.as_ref().ok_or("missing execute body")?,
            );
        }
    }
    if imports != BTreeSet::from(["action", "publicAction", "state", "u64"]) {
        return Err("expected action, publicAction, state and u64 imports".into());
    }
    Ok(bodies)
}

struct Body<'a> {
    ir: &'a ServiceIr,
    action: &'a ActionIr,
    reads: BTreeSet<usize>,
    writes: BTreeSet<usize>,
}

impl Body<'_> {
    fn state(&self, name: &str) -> Result<usize> {
        self.ir
            .states
            .iter()
            .position(|s| s.name == name)
            .ok_or_else(|| format!("unknown state {name}"))
    }

    // Source identifiers never become Rust tokens. Only validated indices,
    // numeric literals and storage byte arrays enter generated code.
    fn expression(&mut self, e: &Expr) -> Result<String> {
        match e {
            Expr::Paren(p) => self.expression(&p.expr),
            Expr::Lit(Lit::BigInt(n)) => n
                .value
                .to_string()
                .parse::<u64>()
                .map(|n| format!("{n}u64"))
                .map_err(|_| "literal outside u64".into()),
            Expr::Member(_) => {
                let ("input", field) = member(e)? else {
                    return Err("expected input field".into());
                };
                let i = self
                    .action
                    .input
                    .iter()
                    .position(|f| f.name == field)
                    .ok_or_else(|| format!("unknown input {field}"))?;
                Ok(format!(
                    "u64::from_le_bytes(data[{}..{}].try_into().ok()?)",
                    i * 8,
                    i * 8 + 8
                ))
            }
            Expr::Bin(b) if b.op == BinaryOp::NullishCoalescing => {
                let (callee, args) = call(&b.left)?;
                let (state, "get") = member(callee)? else {
                    return Err("expected state.get()".into());
                };
                if !args.is_empty() {
                    return Err("get takes no arguments".into());
                }
                let i = self.state(state)?;
                if !self.writes.contains(&i) {
                    self.reads.insert(i);
                }
                let fallback = self.expression(&b.right)?;
                Ok(format!("match s{i} {{ Some(v)=>v, None=>{fallback} }}"))
            }
            Expr::Bin(b) => {
                let op = match b.op {
                    BinaryOp::Add => "checked_add",
                    BinaryOp::Sub => "checked_sub",
                    BinaryOp::Mul => "checked_mul",
                    BinaryOp::Div => "checked_div",
                    BinaryOp::Mod => "checked_rem",
                    _ => return Err("unsupported operator".into()),
                };
                let left = self.expression(&b.left)?;
                let right = self.expression(&b.right)?;
                Ok(format!("({left}).{op}({right})?"))
            }
            _ => Err("expected u64 expression, input field or state.get() ?? default".into()),
        }
    }

    fn emit(mut self, block: &BlockStmt) -> Result<String> {
        let mut body = String::new();
        for stmt in &block.stmts {
            let Stmt::Expr(e) = stmt else {
                return Err("only state.set statements are supported".into());
            };
            let (callee, args) = call(&e.expr)?;
            let ((name, "set"), [expr]) = (member(callee)?, args.as_slice()) else {
                return Err("expected state.set(value)".into());
            };
            let i = self.state(name)?;
            let rhs = self.expression(expr)?;
            body.push_str(&format!("let s{i}=Some({rhs});\n"));
            self.writes.insert(i);
        }
        if self.writes.is_empty() {
            return Err("empty action".into());
        }
        let key = |i: usize| self.ir.states[i].schema.as_bytes();
        let mut out = String::new();
        for i in self.reads {
            out.push_str(&format!("let s{i}=load(&{:?});\n", key(i)))
        }
        out.push_str(&body);
        // All arithmetic must succeed before the first host write.
        for i in self.writes {
            out.push_str(&format!("save(&{:?},s{i}?);\n", key(i)))
        }
        Ok(out)
    }
}

pub struct Program {
    pub rust: String,
    pub abi: serde_json::Value,
}

pub fn compile(source: &str) -> Result<Program> {
    let (ir, ast) = jamscript_parser::parse_service_v03_with_module(source, "native", "0.1.0", &[])
        .map_err(|e| e.to_string())?;
    let mut blocks = bodies(&ast)?;
    let mut schemas = BTreeSet::new();
    for s in &ir.states {
        if s.kind != StateKind::Scalar || s.value_type != TypeIr::U64 || !schemas.insert(&s.schema)
        {
            return Err("expected distinct scalar u64 schemas".into());
        }
    }
    if ir.actions.is_empty() || blocks.len() != ir.actions.len() {
        return Err("expected public actions".into());
    }
    let multi = ir.actions.len() > 1;
    let mut selectors = BTreeSet::new();
    let mut decode = String::from("fn decode(p:&[u8])->Option<(usize,&[u8])>{\n");
    let mut apply=String::from("#[allow(unused_variables)]\nfn apply(p:&[u8],load:impl Fn(&[u8])->Option<u64>,mut save:impl FnMut(&[u8],u64))->Option<()>{\nlet (id,data)=decode(p)?;match id {\n");
    for (i, a) in ir.actions.iter().enumerate() {
        let selector = action_selector(&a.name);
        if a.auth != AuthKind::Public
            || !selectors.insert(selector)
            || a.input.iter().any(|f| f.ty != TypeIr::U64)
        {
            return Err("invalid public action or selector collision".into());
        }
        let offset = if multi { 8 } else { 0 };
        let len = offset + a.input.len() * 8;
        let guard = if multi {
            format!(" && p.starts_with(&{selector:?})")
        } else {
            String::new()
        };
        decode.push_str(&format!(
            "if p.len()=={len}{guard} {{return Some(({i},&p[{offset}..]))}}\n"
        ));
        let body = Body {
            ir: &ir,
            action: a,
            reads: BTreeSet::new(),
            writes: BTreeSet::new(),
        }
        .emit(blocks.remove(&a.name).ok_or("missing action")?)
        .map_err(|e| format!("{}: {e}", a.name))?;
        apply.push_str(&format!("{i}=>{{\n{body}}},\n"));
    }
    let actions = ir
        .actions
        .iter()
        .map(|a| {
            serde_json::json!({
                "name": a.name,
                "auth": "public",
                "selector": multi.then(|| jamscript_ir::selector_hex(action_selector(&a.name))),
                "fields": a.input.iter().map(|f| &f.name).collect::<Vec<_>>(),
            })
        })
        .collect::<Vec<_>>();
    let storage = ir
        .states
        .iter()
        .map(|s| (&s.name, &s.schema))
        .collect::<BTreeMap<_, _>>();
    Ok(Program {
        rust: decode + "None}\n" + apply.as_str() + "_=>return None,}\nSome(())}\n",
        abi: serde_json::json!({
            "format":"jamscript-native-scalar-v1", "encoding":"u64-le",
            "actions":actions, "storage":storage,
        }),
    })
}
