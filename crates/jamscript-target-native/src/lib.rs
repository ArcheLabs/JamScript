//! Checked scalar and address map subset for the standalone JAM guest.
mod maps;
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

const RESERVED: [&str; 12] = [
    "wallet",
    "record",
    "stateMap",
    "address",
    "query",
    "ctx",
    "input",
    "state",
    "u64",
    "bool",
    "action",
    "publicAction",
];
fn bodies<'a>(ast: &'a Module) -> Result<BTreeMap<String, &'a BlockStmt>> {
    let mut imports = BTreeSet::new();
    let mut bodies = BTreeMap::new();
    let mut names = BTreeSet::from(RESERVED);
    let mut types = BTreeSet::new();
    let mut records = BTreeSet::new();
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
            let ctor = ident(func)?;
            types.insert(ctor);
            if exported && ctor == "query" {
                ident(arg)?;
                continue;
            }
            let props = properties(arg)?;
            if !exported && ctor == "record" {
                if props.is_empty() {
                    return Err("empty record".into());
                }
                for k in props.keys() {
                    types.insert(ident(value(&props, k)?)?);
                }
                records.insert(name);
                continue;
            }
            if !exported && ctor == "stateMap" {
                if props.len() != 3
                    || ident(value(&props, "key")?)? != "address"
                    || !matches!(value(&props, "schema")?, Expr::Lit(Lit::Str(_)))
                {
                    return Err("expected stateMap with address key".into());
                }
                types.insert("address");
                let ty = ident(value(&props, "value")?)?;
                if !records.contains(ty) {
                    types.insert(ty);
                }
                continue;
            }
            if !exported {
                if ident(func)? != "state"
                    || props.len() != 2
                    || !matches!(ident(value(&props, "value")?)?, "u64" | "bool")
                    || !matches!(value(&props, "schema")?, Expr::Lit(Lit::Str(_)))
                {
                    return Err("expected scalar state".into());
                }
                types.insert(ident(value(&props, "value")?)?);
                continue;
            }
            let (auth, params) = call(value(&props, "auth")?)?;
            if ident(func)? != "action"
                || props.len() != 3
                || !matches!(ident(auth)?, "publicAction" | "wallet")
                || !params.is_empty()
            {
                return Err("expected publicAction() or wallet()".into());
            }
            types.insert(ident(auth)?);
            let fields = properties(value(&props, "input")?)?;
            for k in fields.keys() {
                let ty = ident(value(&fields, k)?)?;
                types.insert(ty);
                if !matches!(ty, "bool" | "u64" | "address") {
                    return Err("expected u64, bool or address field".into());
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
    types.insert("action");
    if !types.is_subset(&imports)
        || !imports.is_subset(&BTreeSet::from([
            "action",
            "publicAction",
            "wallet",
            "state",
            "u64",
            "bool",
            "address",
            "stateMap",
            "record",
            "query",
        ]))
    {
        return Err("missing or unsupported jam imports".into());
    }
    Ok(bodies)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Scalar {
    U64,
    Bool,
    Address,
    Record(usize),
}

impl Scalar {
    fn of(ty: &TypeIr) -> Result<Self> {
        match ty {
            TypeIr::U64 => Ok(Self::U64),
            TypeIr::Bool => Ok(Self::Bool),
            TypeIr::Address => Ok(Self::Address),
            _ => Err("expected a fixed-width field".into()),
        }
    }
    fn decode(self, src: &str, pos: usize) -> String {
        let end = pos + self.width();
        match self {
            Self::Bool => format!("(match {src}[{pos}] {{0=>false,1=>true,_=>return None}})"),
            Self::U64 => format!("u64::from_le_bytes({src}[{pos}..{end}].try_into().ok()?)"),
            Self::Address => format!("<[u8;32]>::try_from(&{src}[{pos}..{end}]).ok()?"),
            Self::Record(_) => unreachable!(),
        }
    }
    fn width(self) -> usize {
        match self {
            Self::U64 => 8,
            Self::Bool => 1,
            Self::Address => 32,
            Self::Record(_) => unreachable!(),
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::U64 => "u64",
            Self::Bool => "bool",
            Self::Address => "address",
            Self::Record(_) => "record",
        }
    }
}

#[derive(Clone)]
struct Value(Scalar, String);
impl Value {
    fn expect(self, ty: Scalar) -> Result<String> {
        if self.0 != ty {
            return Err(format!("expected {}, got {}", ty.name(), self.0.name()));
        }
        Ok(self.1)
    }
}

struct Body<'a> {
    ir: &'a ServiceIr,
    action: &'a ActionIr,
    mapped: bool,
    locals: BTreeMap<String, Value>,
    states: BTreeSet<usize>,
    writes: BTreeSet<usize>,
}

impl Body<'_> {
    fn state(&mut self, name: &str) -> Result<usize> {
        let i = self
            .ir
            .states
            .iter()
            .position(|s| s.name == name)
            .ok_or_else(|| format!("unknown state {name}"))?;
        self.states.insert(i);
        Ok(i)
    }

    fn expression(&mut self, e: &Expr) -> Result<Value> {
        use Scalar::*;
        match e {
            Expr::Paren(p) => self.expression(&p.expr),
            Expr::Ident(id) => self
                .locals
                .get(id.sym.as_ref())
                .cloned()
                .ok_or_else(|| format!("unknown local {}", id.sym)),
            Expr::Lit(Lit::Str(s)) => {
                let text = s.value.as_str();
                let hex = text.strip_prefix("0x").ok_or("expected hex address")?;
                if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err("expected 32-byte address literal".into());
                }
                let mut address = [0u8; 32];
                for (i, b) in address.iter_mut().enumerate() {
                    *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16)
                        .map_err(|_| "invalid hex")?;
                }
                Ok(Value(Address, format!("{address:?}")))
            }
            Expr::Lit(Lit::Bool(b)) => Ok(Value(Bool, b.value.to_string())),
            Expr::Lit(Lit::BigInt(n)) => n
                .value
                .to_string()
                .parse::<u64>()
                .map(|n| Value(U64, format!("{n}u64")))
                .map_err(|_| "literal outside u64".into()),
            Expr::Unary(u) if u.op == UnaryOp::Bang => {
                let inner = self.expression(&u.arg)?.expect(Bool)?;
                Ok(Value(Bool, format!("!({inner})")))
            }
            Expr::Member(_) => {
                let (owner, field) = member(e)?;
                if owner != "input" {
                    return self.field(owner, field);
                }
                let mut pos = 0;
                for f in &self.action.input {
                    let ty = Scalar::of(&f.ty)?;
                    if f.name == field {
                        return Ok(Value(ty, ty.decode("data", pos)));
                    }
                    pos += ty.width();
                }
                Err(format!("unknown input {field}"))
            }
            Expr::Bin(b) if b.op == BinaryOp::NullishCoalescing => {
                let (callee, args) = call(&b.left)?;
                let (state, "get") = member(callee)? else {
                    return Err("expected state.get()".into());
                };
                let i = self.state(state)?;
                if self.ir.states[i].kind == StateKind::Map {
                    return self.map_get(i, &args, &b.right);
                }
                if !args.is_empty() {
                    return Err("get takes no arguments".into());
                }

                let ty = Scalar::of(&self.ir.states[i].value_type)?;
                let fallback = self.expression(&b.right)?.expect(ty)?;
                let key = self.ir.states[i].schema.as_bytes();
                let convert = match ty {
                    U64 => "v",
                    Address | Record(_) => unreachable!(),
                    Bool => "match v {0=>false,1=>true,_=>return None}",
                };
                let read = if self.mapped {
                    format!("match s{i} {{ Some(v)=>Some(v), None=>match load(&{key:?}) {{Some(bytes)=>Some(u64::from_le_bytes(bytes.try_into().ok()?)),None=>None}} }}")
                } else {
                    format!("s{i}.or_else(||load(&{key:?}))")
                };
                Ok(Value(
                    ty,
                    format!("(match {read} {{Some(v)=>{convert},None=>{fallback}}})"),
                ))
            }
            Expr::Bin(b) => {
                let lhs = self.expression(&b.left)?;
                let rhs = self.expression(&b.right)?;
                let ty = lhs.0;
                if matches!(ty, Record(_)) {
                    return Err("compare record fields explicitly".into());
                }
                let right = rhs.expect(ty)?;
                let left = lhs.1;
                use BinaryOp::*;
                let op = match (ty, b.op) {
                    (U64, Add) => "checked_add",
                    (U64, Sub) => "checked_sub",
                    (U64, Mul) => "checked_mul",
                    (U64, Div) => "checked_div",
                    (U64, Mod) => "checked_rem",
                    (U64, Lt | LtEq | Gt | GtEq)
                    | (Bool, LogicalAnd | LogicalOr)
                    | (_, EqEqEq | NotEqEq) => {
                        let op = match b.op {
                            Lt => "<",
                            LtEq => "<=",
                            Gt => ">",
                            GtEq => ">=",
                            LogicalAnd => "&&",
                            LogicalOr => "||",
                            EqEqEq => "==",
                            NotEqEq => "!=",
                            _ => unreachable!(),
                        };
                        return Ok(Value(Bool, format!("(({left}) {op} ({right}))")));
                    }
                    _ => return Err(format!("unsupported operator {:?} on {}", b.op, ty.name())),
                };
                Ok(Value(U64, format!("({left}).{op}({right})?")))
            }
            _ => Err("unsupported scalar expression".into()),
        }
    }

    fn block(&mut self, block: &BlockStmt) -> Result<String> {
        let outer = self.locals.clone();
        let mut out = String::new();
        for stmt in &block.stmts {
            match stmt {
                Stmt::Decl(Decl::Var(v)) if v.kind == VarDeclKind::Const && !v.declare => {
                    for d in &v.decls {
                        let Pat::Ident(id) = &d.name else {
                            return Err("expected local identifier".into());
                        };
                        let name = id.id.sym.as_ref();
                        if id.type_ann.is_some()
                            || self.locals.contains_key(name)
                            || RESERVED.contains(&name)
                            || self.ir.states.iter().any(|s| s.name == name)
                            || self.ir.actions.iter().any(|a| a.name == name)
                        {
                            return Err(format!("invalid or shadowed local {name}"));
                        }
                        let Value(ty, rhs) =
                            self.expression(d.init.as_deref().ok_or("missing initializer")?)?;
                        let token = format!("local{}", self.locals.len());
                        out.push_str(&format!("let {token}={rhs};\n"));
                        self.locals.insert(name.into(), Value(ty, token));
                    }
                }
                Stmt::If(branch) => {
                    let cond = self.expression(&branch.test)?.expect(Scalar::Bool)?;
                    let Stmt::Block(yes) = &*branch.cons else {
                        return Err("if requires a block".into());
                    };
                    out.push_str(&format!("if {cond} {{ {} }}", self.block(yes)?));
                    if let Some(alt) = &branch.alt {
                        let Stmt::Block(no) = &**alt else {
                            return Err("else requires a block".into());
                        };
                        out.push_str(&format!("else {{ {} }}", self.block(no)?));
                    }
                }
                Stmt::Expr(e) => {
                    let (callee, args) = call(&e.expr)?;
                    let (name, "set") = member(callee)? else {
                        return Err("expected set".into());
                    };
                    let i = self.state(name)?;
                    if self.ir.states[i].kind == StateKind::Map {
                        out.push_str(&self.map_set(i, &args)?);
                        self.writes.insert(i);
                        continue;
                    }
                    let [expr] = args.as_slice() else {
                        return Err("expected state.set(value)".into());
                    };
                    let ty = Scalar::of(&self.ir.states[i].value_type)?;
                    let rhs = self.expression(expr)?.expect(ty)?;
                    out.push_str(&format!("s{i}=Some(u64::from({rhs}));\n"));
                    self.writes.insert(i);
                }
                _ => return Err("expected const, if or state.set".into()),
            }
        }
        self.locals = outer;
        Ok(out)
    }

    fn emit(mut self, block: &BlockStmt) -> Result<String> {
        let body = self.block(block)?;
        if self.writes.is_empty() {
            return Err("empty action".into());
        }
        let mut out = String::new();
        for i in self.states {
            if self.ir.states[i].kind == StateKind::Map {
                continue;
            }
            out.push_str(&format!("let mut s{i}:Option<u64>=None;\n"))
        }
        out.push_str(&body);
        for i in self.writes {
            if self.ir.states[i].kind == StateKind::Map {
                continue;
            }
            let word = if self.mapped { "&v.to_le_bytes()" } else { "v" };
            out.push_str(&format!(
                "if let Some(v)=s{i} {{save(&{:?},{word});}}\n",
                self.ir.states[i].schema.as_bytes()
            ))
        }
        Ok(out)
    }
}

pub struct Program {
    pub rust: String,
    pub abi: serde_json::Value,
}

pub fn compile(source: &str) -> Result<Program> {
    compile_with_domain(source, None)
}

pub fn compile_with_domain(source: &str, domain: Option<[u8; 32]>) -> Result<Program> {
    compile_wallet(source, domain, false)
}

pub fn compile_wallet(source: &str, domain: Option<[u8; 32]>, dual: bool) -> Result<Program> {
    if dual && domain.is_none() {
        return Err("dual wallet requires signing domain".into());
    }
    let (ir, ast) = jamscript_parser::parse_service_v03_with_module(source, "native", "0.1.0", &[])
        .map_err(|e| e.to_string())?;
    let mut blocks = bodies(&ast)?;
    let mut storage = BTreeMap::new();
    let mut storage_types = BTreeMap::new();
    let mapped = ir.states.iter().any(|s| s.kind == StateKind::Map);
    let signed = ir.actions.iter().any(|a| a.auth == AuthKind::Wallet);
    if signed != domain.is_some() || (signed && !mapped) {
        return Err("wallet maps require a signing domain, public services must omit it".into());
    }
    let mut layouts = BTreeMap::new();
    let mut schemas = BTreeSet::new();
    for s in &ir.states {
        if !schemas.insert(&s.schema) {
            return Err("expected distinct storage schemas".into());
        }
        storage.insert(&s.name, &s.schema);
        if s.kind == StateKind::Map {
            layouts.insert(&s.name, maps::layout(s)?);
        } else {
            if signed && s.schema.starts_with('\0') {
                return Err("reserved nonce namespace".into());
            }
            if mapped
                && s.schema.as_bytes().first()
                    == Some(&service_runtime_core::APPLICATION_KEY_CLASS_V1)
            {
                return Err("scalar schema conflicts with map namespace".into());
            }
            let ty = Scalar::of(&s.value_type)?.name();
            storage_types.insert(&s.name, ty);
            layouts.insert(&s.name, serde_json::json!(ty));
        }
    }
    if ir.actions.is_empty() || blocks.len() != ir.actions.len() {
        return Err("expected public actions".into());
    }
    let mixed = mapped
        || ir
            .actions
            .iter()
            .any(|a| a.input.iter().any(|f| f.ty != TypeIr::U64))
        || ir.states.iter().any(|s| s.value_type == TypeIr::Bool);
    let multi = ir.actions.len() > 1;
    let mut selectors = BTreeSet::new();
    let mut actions = Vec::new();
    let mut decode = String::from("fn decode(p:&[u8])->Option<(usize,&[u8])>{\n");
    let mut apply=String::from("#[allow(unused_variables,unused_mut,unused_assignments,unused_parens)]\nfn apply(p:&[u8],load:impl Fn(&[u8])->Option<u64>,mut save:impl FnMut(&[u8],u64))->Option<()>{\nlet (id,data)=decode(p)?;match id {\n");
    if mapped {
        apply=include_str!("map_runtime.inc").to_string()+"
        #[allow(unused_variables,unused_mut,unused_assignments,unused_parens)]
        fn apply_bytes(p:&[u8],load:impl Fn(&[u8])->Option<Bytes>,mut save:impl FnMut(&[u8],&[u8]))->Option<()>{
            let (id,data)=decode(p)?;
            let mut pending=Pending::new();
            match id {";
    }
    for (i, a) in ir.actions.iter().enumerate() {
        let selector = action_selector(&a.name);
        if signed
            && (a.auth != AuthKind::Wallet
                || !a
                    .input
                    .first()
                    .is_some_and(|f| f.name == "from" && f.ty == TypeIr::Address))
        {
            return Err("all wallet actions require from: address as their first field".into());
        }
        if (!signed && a.auth != AuthKind::Public) || !selectors.insert(selector) {
            return Err("invalid public action or selector collision".into());
        }
        let offset = if multi { 8 } else { 0 };
        let mut len = offset;
        let mut guard = if multi {
            format!(" && p.starts_with(&{selector:?})")
        } else {
            String::new()
        };
        let mut field_types = Vec::new();
        for field in &a.input {
            let ty = Scalar::of(&field.ty)?;
            if ty == Scalar::Bool {
                guard.push_str(&format!(" && p[{len}]<=1"))
            }
            field_types.push(ty.name());
            len += ty.width();
        }
        decode.push_str(&format!(
            "if p.len()=={len}{guard} {{return Some(({i},&p[{offset}..]))}}\n"
        ));
        let body = Body {
            ir: &ir,
            action: a,
            mapped,
            states: BTreeSet::new(),
            locals: BTreeMap::new(),
            writes: BTreeSet::new(),
        }
        .emit(blocks.remove(&a.name).ok_or("missing action")?)
        .map_err(|e| format!("{}: {e}", a.name))?;
        apply.push_str(&format!("{i}=>{{\n{body}}},\n"));
        let mut info = serde_json::json!({
            "name": a.name,
            "auth": if dual {"dual-v1"} else if signed {"ed25519-v1"} else {"public"},
            "selector": multi.then(|| jamscript_ir::selector_hex(selector)),
            "fields": a.input.iter().map(|f| &f.name).collect::<Vec<_>>(),
        });
        if mixed {
            info["types"] = serde_json::json!(field_types);
        }
        actions.push(info);
    }
    let mut abi = serde_json::json!({
        "format":"jamscript-native-scalar-v1", "encoding":"u64-le",
        "actions":actions,"storage":storage,
    });
    if mixed {
        abi["format"] = "jamscript-native-scalar-v2".into();
        abi["encoding"] = "packed-le".into();
        abi["storageTypes"] = serde_json::json!(storage_types);
    }
    if !ir.queries.is_empty() {
        abi["queries"] = serde_json::json!(ir
            .queries
            .iter()
            .map(|q| (&q.name, &q.state))
            .collect::<BTreeMap<_, _>>());
    }
    apply.push_str("_=>return None,}\n");
    if mapped {
        abi["format"] = "jamscript-native-map-v1".into();
        abi["storageTypes"] = serde_json::json!(layouts);
        apply.push_str("for (key,value) in pending {save(&key,&value);} Some(())}\n");
    } else {
        apply.push_str("Some(())}\n");
        apply.push_str(include_str!("scalar_runtime.inc"));
    }
    if let Some(d) = domain {
        abi["domain"] = serde_json::json!(d);
    }
    apply.push_str(&format!(
        "const SIGNING_DOMAIN:Option<[u8;32]>={domain:?};\n"
    ));
    apply.push_str(&format!("const DUAL:bool={dual};\n"));
    if dual {
        apply.push_str(
            "#[cfg(target_arch=\"riscv64\")] polkavm_derive::min_stack_size!(1024*1024);\n",
        );
    }
    Ok(Program {
        rust: decode + "None}\n" + apply.as_str(),
        abi,
    })
}
