//! JSON null 不能写成 nil。所有传入数组都带同一代次的标记，清空后仍能按数组返回。
use mlua::{Error, IntoLua, Lua, Result, Table, Value};
use serde_json::Value as Json;

const MAX_INTEGER: u64 = (1 << 53) - 1;
// 与 JSON 接收端的嵌套限制一致，避免插件返回的深表耗尽原生栈。
const MAX_DEPTH: usize = 128;

pub(super) fn representable(value: &Json) -> bool {
    fn check(value: &Json, depth: usize) -> bool {
        match value {
            Json::Number(n) => n.as_f64().is_some_and(|n| n.abs() <= MAX_INTEGER as f64),
            Json::Object(fields) => {
                depth < MAX_DEPTH && fields.values().all(|v| check(v, depth + 1))
            }
            Json::Array(items) => depth < MAX_DEPTH && items.iter().all(|v| check(v, depth + 1)),
            _ => true,
        }
    }
    check(value, 0)
}

pub(super) fn text(value: Value) -> Result<String> {
    let Value::String(s) = value else {
        return Err(Error::runtime("expected UTF-8 string"));
    };
    Ok(s.to_str()?.to_owned())
}

pub(super) fn array_len(table: &Table) -> Result<usize> {
    let len = table.raw_len();
    let mut count = 0;
    table.for_each(|k: Value, _: Value| {
        if !matches!(k, Value::Integer(i) if i > 0 && i as usize <= len) {
            return Err(Error::runtime("expected a dense array"));
        }
        count += 1;
        Ok(())
    })?;
    if count != len {
        return Err(Error::runtime("expected a dense array"));
    }
    Ok(len)
}

pub(super) struct JsonTables(Table);

impl JsonTables {
    pub(super) fn install(lua: &Lua, module: &Table) -> Result<Self> {
        let marker = lua.create_table()?;
        module.set("null", Value::NULL)?;
        let array = marker.clone();
        module.set(
            "array",
            lua.create_function(move |lua, items: Option<Table>| {
                let table = match items {
                    Some(t) => {
                        array_len(&t)?;
                        t
                    }
                    None => lua.create_table()?,
                };
                table.set_metatable(Some(array.clone()))?;
                Ok(table)
            })?,
        )?;
        let tables = Self(marker.clone());
        module.set(
            "is_array",
            lua.create_function(move |_, value: Value| {
                Ok(matches!(value, Value::Table(t) if tables.is_array(&t)))
            })?,
        )?;
        Ok(Self(marker))
    }

    fn is_array(&self, table: &Table) -> bool {
        table.raw_len() > 0 || table.metatable().as_ref() == Some(&self.0)
    }

    pub(super) fn decode(&self, lua: &Lua, value: Json) -> Result<Value> {
        match value {
            Json::Null => Ok(Value::NULL),
            Json::Bool(b) => b.into_lua(lua),
            Json::Number(n) => n.as_f64().expect("validated MCP number").into_lua(lua),
            Json::String(s) => s.into_lua(lua),
            Json::Array(items) => {
                let t = lua.create_table_with_capacity(items.len(), 0)?;
                t.set_metatable(Some(self.0.clone()))?;
                for (i, v) in items.into_iter().enumerate() {
                    t.raw_set(i + 1, self.decode(lua, v)?)?;
                }
                Ok(Value::Table(t))
            }
            Json::Object(fields) => {
                let t = lua.create_table_with_capacity(0, fields.len())?;
                for (k, v) in fields {
                    t.raw_set(k, self.decode(lua, v)?)?;
                }
                Ok(Value::Table(t))
            }
        }
    }

    pub(super) fn structured(&self, value: Value) -> Result<Option<Json>> {
        if value.is_nil() {
            return Ok(None);
        }
        let result = self.encode(value, &mut Vec::new())?;
        if !result.is_object() {
            return Err(Error::runtime("expected a structured object"));
        }
        Ok(Some(result))
    }

    fn encode(&self, value: Value, parents: &mut Vec<Table>) -> Result<Json> {
        Ok(match value {
            v if v.is_null() => Json::Null,
            Value::Boolean(b) => b.into(),
            Value::String(s) => Json::String(s.to_str()?.to_owned()),
            Value::Integer(i) if i.unsigned_abs() <= MAX_INTEGER => i.into(),
            Value::Number(n) if n.abs() <= MAX_INTEGER as f64 => n.into(),
            Value::Table(t) => {
                if parents.len() >= MAX_DEPTH || parents.contains(&t) {
                    return Err(Error::runtime("cyclic or deeply nested MCP value"));
                }
                parents.push(t.clone());
                let result = if self.is_array(&t) {
                    let len = array_len(&t)?;
                    let mut items = Vec::with_capacity(len);
                    for i in 1..=len {
                        items.push(self.encode(t.raw_get(i)?, parents)?);
                    }
                    Json::Array(items)
                } else {
                    let mut fields = serde_json::Map::new();
                    for pair in t.pairs::<Value, Value>() {
                        let (key, value) = pair?;
                        fields.insert(text(key)?, self.encode(value, parents)?);
                    }
                    Json::Object(fields)
                };
                parents.pop();
                result
            }
            _ => return Err(Error::runtime("invalid MCP JSON value")),
        })
    }
}
