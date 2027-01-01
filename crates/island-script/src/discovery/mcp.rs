//! MCP 声明只随入口读取。目录和校验器共享同一份已接受的契约。
use super::{
    ReadError,
    header::{Declaration, Section},
};
use jsonschema::{Draft, PatternOptions, Validator, error::ValidationErrorKind};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Arc, LazyLock};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpKind {
    Tool,
    Resource,
    Prompt,
}

#[derive(Clone, Debug)]
pub struct McpDeclaration {
    pub name: Arc<str>,
    pub kind: McpKind,
    pub description: Arc<str>,
    pub title: Option<Arc<str>>,
    contract: Arc<Contract>,
}

#[derive(Debug)]
struct Contract {
    fields: Value,
    fingerprint: String,
    input: Option<Validator>,
    output: Option<Validator>,
}

impl McpDeclaration {
    /// 授权另外绑定插件及来源，版本、声明顺序和排版变化不影响本项。
    pub fn fingerprint(&self) -> String {
        self.contract.fingerprint.clone()
    }

    pub fn descriptor(&self, plugin: &str) -> Value {
        let mut item = self.contract.fields.clone();
        item["name"] = format!("{plugin}.{}", self.name).into();
        if self.kind == McpKind::Resource {
            item["uri"] = format!("island://plugins/{plugin}/{}", self.name).into();
        }
        item
    }

    pub fn validate_input(&self, args: &Value) -> Result<(), String> {
        let Some(object) = args.as_object() else {
            return Err("参数须为 JSON 对象".into());
        };
        let Some(input) = &self.contract.input else {
            return object
                .is_empty()
                .then_some(())
                .ok_or_else(|| "本项不接受参数".into());
        };
        input.validate(args).map_err(|error| {
            // 实例路径、额外键名和原始错误都可能包含调用方数据。只引用公开声明。
            let path = error.evaluation_path();
            match error.kind() {
                ValidationErrorKind::Required { property } => {
                    format!("请按声明 {path} 补充必填字段 {property}")
                }
                _ => format!("参数不符合声明，请检查 {path}"),
            }
        })
    }

    pub fn validate_output(&self, structured: Option<&Value>) -> bool {
        match structured {
            None => self.contract.output.is_none(),
            Some(value) => {
                value.is_object()
                    && self
                        .contract
                        .output
                        .as_ref()
                        .is_none_or(|schema| schema.is_valid(value))
            }
        }
    }
}

pub(super) fn parse(
    plugin: &str,
    section: &Section<'_>,
) -> Result<Arc<[McpDeclaration]>, ReadError> {
    let mut items = Vec::new();
    for (name, item) in section.doc.iter() {
        let d = section.declaration(name, item)?;
        if items.len() == 64 {
            return Err(ReadError::at(
                d.line,
                format!("{name:?} 超出每插件 64 项 MCP 声明的上限"),
            ));
        }
        if !(1..=63).contains(&name.len())
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || plugin.len() + 1 + name.len() > 128
        {
            return Err(ReadError::at(
                d.line,
                format!(
                    "{name:?} 须为 1–63 个 ASCII 字母、数字、下划线或连字符，MCP 全名最长 128 个字符"
                ),
            ));
        }
        items.push(declaration(&d)?);
    }
    Ok(items.into())
}

fn declaration(d: &Declaration<'_>) -> Result<McpDeclaration, ReadError> {
    const COMMON: &[&str] = &["kind", "description", "title"];
    let kind: String = d.required("kind")?;
    let description: String = d.required("description")?;
    let title = d.optional::<String>("title")?;
    if description.trim().is_empty() {
        return Err(d.error("description", "说明不能为空"));
    }
    let mut fields = json!({"description": description});
    if let Some(title) = &title {
        if title.trim().is_empty() {
            return Err(d.error("title", "标题不能为空"));
        }
        fields["title"] = json!(title);
    }
    let mut input = None;
    let mut output = None;
    let item_kind = match kind.as_str() {
        "tool" => {
            d.check_fields(COMMON, &["inputSchema", "outputSchema", "annotations"])?;
            input = Some(schema(
                d,
                "inputSchema",
                d.required("inputSchema")?,
                &mut fields,
            )?);
            if let Some(source) = d.optional("outputSchema")? {
                output = Some(schema(d, "outputSchema", source, &mut fields)?);
            }
            if let Some(annotations) = d.optional::<toml::Table>("annotations")? {
                for (name, value) in &annotations {
                    let valid = match name.as_str() {
                        "title" => value.as_str().is_some_and(|v| !v.trim().is_empty()),
                        "readOnlyHint" | "destructiveHint" | "idempotentHint" | "openWorldHint" => {
                            value.is_bool()
                        }
                        _ => false,
                    };
                    if !valid {
                        return Err(d.error("annotations", format!("无效的工具注解 {name:?}")));
                    }
                }
                fields["annotations"] = json!(annotations);
            }
            McpKind::Tool
        }
        "resource" => {
            d.check_fields(COMMON, &["mimeType"])?;
            let mime: String = d.required("mimeType")?;
            if !text_mime(&mime) {
                return Err(d.error("mimeType", "资源须为 UTF-8 文本的 MIME 类型"));
            }
            fields["mimeType"] = mime.into();
            McpKind::Resource
        }
        "prompt" => {
            d.check_fields(COMMON, &["arguments"])?;
            if let Some(args) = d.optional::<Vec<Argument>>("arguments")? {
                input = Some(prompt_input(d, &args)?);
                fields["arguments"] = json!(args);
            }
            McpKind::Prompt
        }
        _ => return Err(d.error("kind", "请填写 tool、resource 或 prompt")),
    };
    fields.sort_all_objects();
    let bytes = serde_json::to_vec(&(d.key, kind, &fields)).expect("JSON values serialize");
    Ok(McpDeclaration {
        name: d.key.into(),
        kind: item_kind,
        description: description.into(),
        title: title.map(Into::into),
        contract: Arc::new(Contract {
            fields,
            fingerprint: island_http::sha256(&bytes),
            input,
            output,
        }),
    })
}

fn text_mime(mime: &str) -> bool {
    static TEXT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?i-u)\A(?:text/[a-z0-9][a-z0-9!#$&^_.+-]{0,126}|application/(?:json|xml)|[a-z0-9-]+/[a-z0-9][a-z0-9!#$&^_.+-]*\+(?:json|xml))(?:[ \t]*;[ \t]*charset=(?:utf-8|"utf-8"))?\z"#,
        ).expect("constant MIME pattern")
    });
    TEXT.is_match(mime)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Argument {
    name: String,
    description: String,
    required: bool,
}

fn prompt_input(d: &Declaration<'_>, args: &[Argument]) -> Result<Validator, ReadError> {
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();
    for arg in args {
        if arg.name.trim().is_empty()
            || arg.name.contains(char::is_control)
            || arg.description.trim().is_empty()
        {
            return Err(d.error("arguments", "请填写有效的提示词参数名和说明"));
        }
        if properties
            .insert(arg.name.clone(), json!({"type":"string"}))
            .is_some()
        {
            return Err(d.error("arguments", format!("重复的提示词参数 {:?}", arg.name)));
        }
        if arg.required {
            required.push(&arg.name);
        }
    }
    let schema = json!({
        "type":"object", "properties":properties, "required":required, "additionalProperties":false
    });
    compile(&schema).map_err(|e| d.error("arguments", e))
}

fn schema(
    d: &Declaration<'_>,
    field: &str,
    source: String,
    fields: &mut Value,
) -> Result<Validator, ReadError> {
    if source.len() > 32 * 1024 {
        return Err(d.error(field, "单份 Schema 不能超过 32 KiB"));
    }
    let schema: Value = serde_json::from_str(&source).map_err(|e| d.error(field, e))?;
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        return Err(d.error(field, "Schema 顶层须声明 type 为 object"));
    }
    let mut budget = 1024;
    check_schema(&schema, &schema, 1, &mut budget).map_err(|e| d.error(field, e))?;
    let validator = compile(&schema).map_err(|e| d.error(field, e))?;
    fields[field] = schema;
    Ok(validator)
}

const DRAFT: Draft = Draft::Draft202012;

fn compile(schema: &Value) -> Result<Validator, jsonschema::ValidationError<'static>> {
    jsonschema::options()
        .with_draft(DRAFT)
        .offline()
        .with_pattern_options(
            PatternOptions::fancy_regex()
                .backtrack_limit(20_000)
                .size_limit(256 * 1024)
                .dfa_size_limit(256 * 1024),
        )
        .build(schema)
}

// 按引用实际展开的路径计数，避免短声明通过反复引用成倍放大校验开销。
// 只遍历草案定义的子 Schema，不能把属性名或 const 中的 "$ref" 当成引用。
fn check_schema(
    root: &Value,
    node: &Value,
    depth: usize,
    budget: &mut usize,
) -> Result<(), &'static str> {
    if depth > 24 || *budget == 0 {
        return Err("Schema 展开后最多 24 层、1024 个子 Schema，不能循环引用");
    }
    *budget -= 1;
    if node
        .get("$schema")
        .is_some_and(|v| v != "https://json-schema.org/draft/2020-12/schema")
    {
        return Err("仅支持 JSON Schema 2020-12");
    }
    let root = if node.get("$id").is_some() {
        node
    } else {
        root
    };
    for key in ["$ref", "$dynamicRef"] {
        if let Some(reference) = node.get(key) {
            let fragment = reference
                .as_str()
                .and_then(|s| s.strip_prefix('#'))
                .and_then(jsonschema::uri::EncodedString::new)
                .and_then(|s| s.decode().to_string().ok())
                .ok_or("仅支持文档内引用")?;
            let target = root
                .pointer(&fragment)
                .or_else(|| {
                    DRAFT
                        .anchor_location(root, &fragment)
                        .and_then(|path| root.pointer(&path))
                })
                .ok_or("文档内引用不存在")?;
            check_schema(root, target, depth + 1, budget)?;
        }
    }
    for child in DRAFT.subresources_of(node) {
        check_schema(root, child, depth + 1, budget)?;
    }
    Ok(())
}
