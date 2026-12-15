//! Generate address-map codecs from the same ordered fields as the JamScript ABI.
use super::*;
use jamscript_ir::StateIr;

fn fields(state: &StateIr) -> Result<Vec<(&str, Scalar)>> {
    match &state.value_type {
        TypeIr::Record { fields } if !fields.is_empty() => fields
            .iter()
            .map(|f| Ok((f.name.as_str(), Scalar::of(&f.ty)?)))
            .collect(),
        ty => Ok(vec![("", Scalar::of(ty)?)]),
    }
}

pub(super) fn layout(state: &StateIr) -> Result<serde_json::Value> {
    if state.key_type != TypeIr::Address {
        return Err("stateMap requires address keys".into());
    }
    let fields = fields(state)?
        .into_iter()
        .map(|(name, ty)| serde_json::json!({"name":name,"type":ty.name()}))
        .collect::<Vec<_>>();
    let prefix = service_runtime_core::application_key_v1(state.schema.as_bytes(), &[])
        .map_err(|_| "invalid map schema")?;
    Ok(
        serde_json::json!({"key":"address","prefix":prefix,"record":matches!(state.value_type,TypeIr::Record{..}),"fields":fields}),
    )
}

impl Body<'_> {
    fn map_key(&mut self, i: usize, expr: &Expr) -> Result<String> {
        let schema = self.ir.states[i].schema.as_bytes();
        let prefix = service_runtime_core::application_key_v1(schema, &[])
            .map_err(|_| "invalid map schema")?;
        let key = self.expression(expr)?.expect(Scalar::Address)?;
        Ok(format!("map_key(&{prefix:?},{key})"))
    }

    fn map_ty(&self, i: usize) -> Result<Scalar> {
        match &self.ir.states[i].value_type {
            TypeIr::Record { .. } => Ok(Scalar::Record(i)),
            ty => Scalar::of(ty),
        }
    }

    fn map_value(&mut self, i: usize, expr: &Expr) -> Result<String> {
        let ty = self.map_ty(i)?;
        if let (Scalar::Record(_), Expr::Object(_)) = (ty, expr) {
            let props = properties(expr)?;
            let fields = fields(&self.ir.states[i])?;
            if props.len() != fields.len() {
                return Err("record field count mismatch".into());
            }
            let mut result = String::from("(");
            for (name, field_ty) in fields {
                let rhs = self.expression(value(&props, name)?)?.expect(field_ty)?;
                result.push_str(&format!("{rhs},"));
            }
            result.push(')');
            Ok(result)
        } else {
            self.expression(expr)?.expect(ty)
        }
    }

    pub(super) fn field(&self, local: &str, field: &str) -> Result<Value> {
        let Some(Value(Scalar::Record(i), token)) = self.locals.get(local) else {
            return Err("expected a record local".into());
        };
        let fields = fields(&self.ir.states[*i])?;
        let index = fields
            .iter()
            .position(|(name, _)| *name == field)
            .ok_or_else(|| format!("unknown field {field}"))?;
        Ok(Value(fields[index].1, format!("{token}.{index}")))
    }

    pub(super) fn map_get(&mut self, i: usize, args: &[&Expr], fallback: &Expr) -> Result<Value> {
        let [address] = args else {
            return Err("map.get requires one address".into());
        };
        let key = self.map_key(i, address)?;
        let fallback = self.map_value(i, fallback)?;
        let ty = self.map_ty(i)?;
        let mut parts = Vec::new();
        let mut pos = 0;
        for (_, field) in fields(&self.ir.states[i])? {
            parts.push(field.decode("raw", pos));
            pos += field.width();
        }
        let decoded = if matches!(ty, Scalar::Record(_)) {
            format!("({},)", parts.join(","))
        } else {
            parts.remove(0)
        };
        Ok(Value(ty,format!("(match staged_read(&pending,&load,&{key}) {{Some(raw)=>{{if raw.len()!={pos}{{return None}} {decoded}}},None=>{fallback}}})")))
    }

    pub(super) fn map_set(&mut self, i: usize, args: &[&Expr]) -> Result<String> {
        let [address, rhs] = args else {
            return Err("map.set requires address and value".into());
        };
        let key = self.map_key(i, address)?;
        let rhs = self.map_value(i, rhs)?;
        let mut out =
            format!("{{let key={key};let item={rhs};let mut bytes=jam_alloc::vec::Vec::new();");
        for (index, (_, ty)) in fields(&self.ir.states[i])?.into_iter().enumerate() {
            let v = if matches!(self.map_ty(i)?, Scalar::Record(_)) {
                format!("item.{index}")
            } else {
                "item".into()
            };
            match ty {
                Scalar::U64 => {
                    out.push_str(&format!("bytes.extend_from_slice(&{v}.to_le_bytes());"))
                }
                Scalar::Bool => out.push_str(&format!("bytes.push(u8::from({v}));")),
                Scalar::Address => out.push_str(&format!("bytes.extend_from_slice(&{v});")),
                Scalar::Record(_) => unreachable!(),
            }
        }
        out.push_str("stage(&mut pending,key,bytes);}");
        Ok(out)
    }
}
