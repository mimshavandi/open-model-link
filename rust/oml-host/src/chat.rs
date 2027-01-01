//! A chat or embeddings request checked against the grant (spec 03 §3.4, 04 §4.1, §4.5,
//! §4.6), in the order of checks of 04 §4.9, and turned into what the model server is sent.

use base64::Engine;
use oml_proto::error::{ApiError, ErrorType};
use serde_json::{Map, Value, json};

use crate::host::{Grant, GrantCapability};

/// A chat request that passed every check that needs only the request and the grant.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatPlan {
    /// The grant's capability the request runs under.
    pub capability: String,
    /// The model id that runs it.
    pub model: String,
    pub stream: bool,
    /// What to send to the model server: the app's request with `model` set to the model
    /// id, the ignored fields left out and `developer` messages turned into `system`.
    pub request: Value,
}

/// What is wrong with a request, by the check that found it. The first in the order of 04
/// §4.9 is the one answered.
#[derive(Default)]
struct Found {
    invalid: Option<ApiError>,
    unsupported: Option<ApiError>,
    has_image: bool,
}

impl Found {
    fn invalid(&mut self, param: &str, message: &str) {
        self.invalid.get_or_insert_with(|| {
            ApiError::new(ErrorType::InvalidRequest, message).with_param(param)
        });
    }

    fn unsupported(&mut self, param: &str) {
        self.unsupported.get_or_insert_with(|| {
            ApiError::new(
                ErrorType::UnsupportedParameter,
                "This host doesn't support that field.",
            )
            .with_param(param)
        });
    }
}

/// The fields of `object` that are not null: a null field counts as absent (04 §4.1).
fn present(object: &Map<String, Value>) -> impl Iterator<Item = (&String, &Value)> {
    object.iter().filter(|(_, value)| !value.is_null())
}

/// Marks every present field of `object` that is not in `known` as unsupported.
fn only(found: &mut Found, object: &Map<String, Value>, known: &[&str], at: &str) {
    for (name, _) in present(object) {
        if !known.contains(&name.as_str()) {
            let path = if at.is_empty() {
                name.clone()
            } else {
                format!("{at}.{name}")
            };
            found.unsupported(&path);
        }
    }
}

fn get<'a>(object: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    object.get(name).filter(|value| !value.is_null())
}

fn number_in(found: &mut Found, object: &Map<String, Value>, name: &str, low: f64, high: f64) {
    if let Some(value) = get(object, name) {
        match value.as_f64() {
            Some(n) if (low..=high).contains(&n) => {}
            _ => found.invalid(name, "That field is a number in its range."),
        }
    }
}

fn check_message(found: &mut Found, message: &Value, at: &str) {
    let Some(fields) = message.as_object() else {
        return found.invalid(at, "A message is an object.");
    };
    only(
        found,
        fields,
        &["role", "content", "name", "tool_calls", "tool_call_id"],
        at,
    );
    match get(fields, "role").and_then(Value::as_str) {
        Some("system" | "developer" | "user" | "assistant" | "tool") => {}
        _ => found.invalid(
            &format!("{at}.role"),
            "A message has a role: system, developer, user, assistant or tool.",
        ),
    }
    for name in ["name", "tool_call_id"] {
        if get(fields, name).is_some_and(|v| !v.is_string()) {
            found.invalid(&format!("{at}.{name}"), "That field is a string.");
        }
    }
    if let Some(calls) = get(fields, "tool_calls") {
        let at = format!("{at}.tool_calls");
        match calls.as_array() {
            Some(calls) if calls.iter().all(Value::is_object) => {
                for (index, call) in calls.iter().enumerate() {
                    let at = format!("{at}[{index}]");
                    let call = call.as_object().expect("checked above");
                    only(found, call, &["id", "type", "function"], &at);
                    for name in ["id", "type"] {
                        if get(call, name).is_some_and(|v| !v.is_string()) {
                            found.invalid(&format!("{at}.{name}"), "That field is a string.");
                        }
                    }
                    match get(call, "function").and_then(Value::as_object) {
                        Some(function) => {
                            for name in ["name", "arguments"] {
                                if !get(function, name).is_some_and(Value::is_string) {
                                    found.invalid(
                                        &format!("{at}.function.{name}"),
                                        "A tool call's function has a name and arguments, as strings.",
                                    );
                                }
                            }
                            only(
                                found,
                                function,
                                &["name", "arguments"],
                                &format!("{at}.function"),
                            );
                        }
                        None => found.invalid(
                            &format!("{at}.function"),
                            "A tool call has a function object.",
                        ),
                    }
                }
            }
            _ => found.invalid(&at, "tool_calls is an array of objects."),
        }
    }
    match get(fields, "content") {
        None | Some(Value::String(_)) => {}
        Some(Value::Array(parts)) => {
            for (index, part) in parts.iter().enumerate() {
                check_part(found, part, &format!("{at}.content[{index}]"));
            }
        }
        Some(_) => found.invalid(
            &format!("{at}.content"),
            "A message's content is a string or an array of parts.",
        ),
    }
}

fn check_part(found: &mut Found, part: &Value, at: &str) {
    let Some(fields) = part.as_object() else {
        return found.invalid(at, "A content part is an object.");
    };
    match get(fields, "type").and_then(Value::as_str) {
        Some("text") => {
            only(found, fields, &["type", "text"], at);
            if !get(fields, "text").is_some_and(Value::is_string) {
                found.invalid(&format!("{at}.text"), "A text part has a text.");
            }
        }
        Some("image_url") => {
            only(found, fields, &["type", "image_url"], at);
            found.has_image = true;
            let inner = format!("{at}.image_url");
            let Some(image) = get(fields, "image_url").and_then(Value::as_object) else {
                return found.invalid(&inner, "An image part has an image_url object.");
            };
            only(found, image, &["url", "detail"], &inner);
            if !matches!(
                get(image, "detail").map(Value::as_str),
                None | Some(Some("auto" | "low" | "high"))
            ) {
                found.invalid(&format!("{inner}.detail"), "detail is auto, low or high.");
            }
            match get(image, "url").and_then(Value::as_str) {
                Some(url) if url.starts_with("data:") => {}
                // The host fetches nothing from the internet for an app (04 §4.5).
                Some(_) => found.unsupported(&format!("{inner}.url")),
                None => found.invalid(&format!("{inner}.url"), "An image_url has a url."),
            }
        }
        // A kind of part this host doesn't know is a field it doesn't support.
        Some(_) => found.unsupported(&format!("{at}.type")),
        None => found.invalid(&format!("{at}.type"), "A content part has a type."),
    }
}

/// The chat request fields this host accepts (§4.5).
const CHAT_FIELDS: &[&str] = &[
    "model",
    "messages",
    "stream",
    "stream_options",
    "max_completion_tokens",
    "max_tokens",
    "temperature",
    "top_p",
    "stop",
    "seed",
    "presence_penalty",
    "frequency_penalty",
    "response_format",
    "tools",
    "tool_choice",
    "parallel_tool_calls",
    "n",
    "user",
    "metadata",
    "store",
];

/// The embeddings request fields this host accepts (§4.6).
const EMBEDDINGS_FIELDS: &[&str] = &["model", "input", "encoding_format", "dimensions"];

/// Required fields, and fields every host ignores (§4.5): not optional parts a host lists.
const NOT_OPTIONAL: &[&str] = &["model", "messages", "input", "user", "metadata", "store"];

/// The optional request fields of chat and embeddings, for `features` in host information
/// (§4.3): taken from the lists the requests are checked against, so the two can't differ.
pub fn optional_fields() -> (Vec<&'static str>, Vec<&'static str>) {
    let optional = |list: &[&'static str]| -> Vec<&'static str> {
        list.iter()
            .copied()
            .filter(|f| !NOT_OPTIONAL.contains(f))
            .collect()
    };
    (optional(CHAT_FIELDS), optional(EMBEDDINGS_FIELDS))
}

/// The checks that need only the request: its shape, and the fields this host supports.
fn check_request(found: &mut Found, fields: &Map<String, Value>) {
    only(found, fields, CHAT_FIELDS, "");
    match get(fields, "messages").and_then(Value::as_array) {
        Some(messages) if !messages.is_empty() => {
            for (index, message) in messages.iter().enumerate() {
                check_message(found, message, &format!("messages[{index}]"));
            }
        }
        _ => found.invalid("messages", "A chat request has at least one message."),
    }
    for name in ["stream", "parallel_tool_calls", "store"] {
        if get(fields, name).is_some_and(|v| !v.is_boolean()) {
            found.invalid(name, "That field is true or false.");
        }
    }
    for name in ["max_completion_tokens", "max_tokens"] {
        if get(fields, name).is_some_and(|v| v.as_u64().is_none_or(|n| n == 0)) {
            found.invalid(name, "That field is a whole number of at least 1.");
        }
    }
    if get(fields, "seed").is_some_and(|v| !v.is_i64() && !v.is_u64()) {
        found.invalid("seed", "seed is a whole number.");
    }
    number_in(found, fields, "temperature", 0.0, 2.0);
    number_in(found, fields, "top_p", 0.0, 1.0);
    number_in(found, fields, "presence_penalty", f64::MIN, f64::MAX);
    number_in(found, fields, "frequency_penalty", f64::MIN, f64::MAX);
    match get(fields, "stop") {
        None | Some(Value::String(_)) => {}
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => {}
        Some(_) => found.invalid("stop", "stop is a string or an array of strings."),
    }
    if get(fields, "user").is_some_and(|v| !v.is_string()) {
        found.invalid("user", "user is a string.");
    }
    if get(fields, "metadata").is_some_and(|v| !v.is_object()) {
        found.invalid("metadata", "metadata is an object.");
    }
    if let Some(options) = get(fields, "stream_options") {
        match options.as_object() {
            Some(options) => {
                only(found, options, &["include_usage"], "stream_options");
                if get(options, "include_usage").is_some_and(|v| !v.is_boolean()) {
                    found.invalid(
                        "stream_options.include_usage",
                        "That field is true or false.",
                    );
                }
            }
            None => found.invalid("stream_options", "stream_options is an object."),
        }
    }
    if let Some(format) = get(fields, "response_format") {
        match format.as_object() {
            Some(format) => {
                only(found, format, &["type", "json_schema"], "response_format");
                match get(format, "type").and_then(Value::as_str) {
                    // A schema with another type would reach the model server without the
                    // grant's `json_output` being asked about.
                    Some("text" | "json_object") => {
                        if get(format, "json_schema").is_some() {
                            found.invalid(
                                "response_format.json_schema",
                                "json_schema goes with the type json_schema only.",
                            );
                        }
                    }
                    // What is inside `json_schema` is the app's data, not request fields.
                    Some("json_schema") => {
                        if !get(format, "json_schema").is_some_and(Value::is_object) {
                            found.invalid(
                                "response_format.json_schema",
                                "A json_schema format has a json_schema object.",
                            );
                        }
                    }
                    _ => found.invalid(
                        "response_format.type",
                        "response_format has a type: text, json_object or json_schema.",
                    ),
                }
            }
            None => found.invalid("response_format", "response_format is an object."),
        }
    }
    if let Some(tools) = get(fields, "tools") {
        match tools.as_array() {
            Some(tools) => {
                for (index, tool) in tools.iter().enumerate() {
                    check_tool(found, tool, &format!("tools[{index}]"));
                }
            }
            None => found.invalid("tools", "tools is an array."),
        }
    }
    if let Some(choice) = get(fields, "tool_choice") {
        match choice {
            Value::String(choice) if matches!(choice.as_str(), "none" | "auto" | "required") => {}
            Value::Object(choice) => {
                only(found, choice, &["type", "function"], "tool_choice");
                let function = get(choice, "function").and_then(Value::as_object);
                if let Some(function) = function {
                    only(found, function, &["name"], "tool_choice.function");
                }
                let named = function.is_some_and(|f| get(f, "name").is_some_and(Value::is_string));
                if get(choice, "type").and_then(Value::as_str) != Some("function") || !named {
                    found.invalid(
                        "tool_choice",
                        "A tool_choice object has type function and a function with a name.",
                    );
                }
            }
            _ => found.invalid(
                "tool_choice",
                "tool_choice is none, auto, required or an object.",
            ),
        }
    }
    match get(fields, "n") {
        None => {}
        Some(n) if n.as_u64() == Some(1) => {}
        Some(n) if n.is_number() => found.unsupported("n"),
        Some(_) => found.invalid("n", "n is a number."),
    }
}

fn check_tool(found: &mut Found, tool: &Value, at: &str) {
    let Some(fields) = tool.as_object() else {
        return found.invalid(at, "A tool is an object.");
    };
    only(found, fields, &["type", "function"], at);
    match get(fields, "type").and_then(Value::as_str) {
        Some("function") => {}
        // Function tools only (04 §4.5).
        Some(_) => found.unsupported(&format!("{at}.type")),
        None => found.invalid(&format!("{at}.type"), "A tool has a type."),
    }
    let inner = format!("{at}.function");
    let Some(function) = get(fields, "function").and_then(Value::as_object) else {
        return found.invalid(&inner, "A tool has a function object.");
    };
    // `parameters` is the app's JSON Schema: data, not request fields.
    only(
        found,
        function,
        &["name", "description", "parameters", "strict"],
        &inner,
    );
    if !get(function, "name").is_some_and(Value::is_string) {
        found.invalid(&format!("{inner}.name"), "A function has a name.");
    }
    if get(function, "description").is_some_and(|v| !v.is_string()) {
        found.invalid(&format!("{inner}.description"), "description is a string.");
    }
    if get(function, "strict").is_some_and(|v| !v.is_boolean()) {
        found.invalid(&format!("{inner}.strict"), "strict is true or false.");
    }
    if get(function, "parameters").is_some_and(|v| !v.is_object()) {
        found.invalid(
            &format!("{inner}.parameters"),
            "parameters is a JSON Schema object.",
        );
    }
}

fn outside(message: &str) -> ApiError {
    ApiError::new(ErrorType::OutsideGrant, message)
}

fn named(capability: &Value) -> Value {
    json!({ "id": capability["id"], "type": capability["type"] })
}

/// The object without its null fields, at every level the request's own fields reach.
fn without_nulls(value: &Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            present(fields)
                .map(|(name, value)| (name.clone(), without_nulls(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(without_nulls).collect()),
        other => other.clone(),
    }
}

/// The capability of the grant that a request's `model` names.
struct Resolved<'a> {
    capability: &'a GrantCapability,
    /// Whether `model` was the capability's id, and not a model id.
    by_capability: bool,
    /// The capability as the manifest declares it.
    declared: Option<&'a Value>,
    /// For `oml.capability`.
    detail: Value,
}

/// Finds the capability that `asked` names: a capability id of the manifest, or a model id
/// bound to a capability whose type `serves` (03 §3.4). Anything else is outside the grant.
fn resolve<'a>(
    grant: &'a Grant,
    asked: &str,
    serves: impl Fn(&str) -> bool,
    not_for_this: &str,
) -> Result<Resolved<'a>, ApiError> {
    let declared = grant.manifest["capabilities"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let by_capability = grant.capabilities.iter().find(|c| c.id == asked);
    let capability = match by_capability {
        Some(capability) => capability,
        None => {
            if let Some(refused) = declared.iter().find(|c| c["id"] == asked) {
                // In the manifest, and not approved by the user.
                return Err(
                    outside("The user did not approve that capability for this app.")
                        .with_detail("capability", named(refused)),
                );
            }
            grant
                .capabilities
                .iter()
                .find(|c| serves(&c.kind) && c.models.iter().any(|m| m == asked))
                .ok_or_else(|| {
                    outside("That model is not one this app may use.").with_param("model")
                })?
        }
    };
    let detail = json!({ "id": capability.id, "type": capability.kind });
    if !serves(&capability.kind) {
        return Err(outside(not_for_this).with_detail("capability", detail));
    }
    Ok(Resolved {
        capability,
        by_capability: by_capability.is_some(),
        declared: declared.iter().find(|c| c["id"] == capability.id.as_str()),
        detail,
    })
}

impl Resolved<'_> {
    /// A model the capability is bound to and the host still has (03 §3.6). Asked for by
    /// id, it is that one.
    fn model(&self, asked: &str, has_model: &dyn Fn(&str) -> bool) -> Result<&String, ApiError> {
        let mut bound = self.capability.models.iter().filter(|m| has_model(m));
        let model = if self.by_capability {
            bound.next()
        } else {
            bound.find(|m| *m == asked)
        };
        model.ok_or_else(|| {
            ApiError::new(
                ErrorType::CapabilityMissing,
                "This computer has no model for that capability yet.",
            )
            .with_detail("capability", self.detail.clone())
        })
    }
}

/// Checks a chat request's body against `grant` and says how to run it, or which error the
/// order of checks gives (04 §4.9, from `invalid_request` to `unsupported_parameter`).
pub fn plan(
    body: &[u8],
    grant: &Grant,
    has_model: &dyn Fn(&str) -> bool,
) -> Result<ChatPlan, ApiError> {
    let invalid = |message: &str| ApiError::new(ErrorType::InvalidRequest, message);
    let request: Value =
        serde_json::from_slice(body).map_err(|_| invalid("The request body is not JSON."))?;
    let fields = request
        .as_object()
        .ok_or_else(|| invalid("A chat request is a JSON object."))?;
    let mut found = Found::default();
    let asked = get(fields, "model").and_then(Value::as_str);
    if asked.is_none() {
        found.invalid("model", "A chat request names a model.");
    }
    check_request(&mut found, fields);
    if let Some(error) = found.invalid.take() {
        return Err(error);
    }
    let asked = asked.unwrap_or_default();

    // The grant: the capability, the model, then the capability's constraints.
    let chat = |kind: &str| kind == "chat" || kind == "vision";
    let resolved = resolve(grant, asked, chat, "That capability is not for chat.")?;
    let (capability, detail) = (resolved.capability, resolved.detail.clone());
    let allows = |name: &str| {
        resolved
            .declared
            .is_some_and(|c| c["constraints"][name] == Value::Bool(true))
    };
    if found.has_image && capability.kind != "vision" {
        return Err(
            outside("That capability does not take images.").with_detail("capability", detail)
        );
    }
    let wants_json = get(fields, "response_format").is_some_and(|format| format["type"] != "text");
    if wants_json && !allows("json_output") {
        return Err(
            outside("The grant doesn't include JSON output for that capability.")
                .with_param("response_format")
                .with_detail("capability", detail),
        );
    }
    for name in ["tools", "tool_choice", "parallel_tool_calls"] {
        if get(fields, name).is_some() && !allows("tool_calls") {
            return Err(
                outside("The grant doesn't include tool calls for that capability.")
                    .with_param(name)
                    .with_detail("capability", detail),
            );
        }
    }
    let model = resolved.model(asked, has_model)?;
    if let Some(error) = found.unsupported.take() {
        return Err(error);
    }

    let mut request = without_nulls(&request);
    let stream = request["stream"] == Value::Bool(true);
    if let Some(fields) = request.as_object_mut() {
        // Ignored fields stay here (04 §4.5): nothing is stored because of `store`, and the
        // model server learns nothing about the app's user.
        for ignored in ["user", "metadata", "store", "n"] {
            fields.remove(ignored);
        }
        fields.insert("model".into(), json!(model));
        for message in fields
            .get_mut("messages")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if message["role"] == "developer" {
                message["role"] = json!("system");
            }
        }
    }
    Ok(ChatPlan {
        capability: capability.id.clone(),
        model: model.clone(),
        stream,
        request,
    })
}

/// An embeddings request that passed every check that needs only the request and the grant.
#[derive(Debug, Clone, PartialEq)]
pub struct EmbeddingsPlan {
    pub capability: String,
    pub model: String,
    /// The app asked for `encoding_format: "base64"`.
    pub base64: bool,
    /// The size the app asked for. Only the model's own size is served (04 §4.6).
    pub dimensions: Option<u64>,
    /// How many texts the request has.
    pub inputs: usize,
    /// What to send to the model server. It is always asked for numbers.
    pub request: Value,
}

/// Checks an embeddings request's body against `grant` (04 §4.6), as [`plan`] does for chat.
pub fn plan_embeddings(
    body: &[u8],
    grant: &Grant,
    has_model: &dyn Fn(&str) -> bool,
) -> Result<EmbeddingsPlan, ApiError> {
    let invalid = |message: &str| ApiError::new(ErrorType::InvalidRequest, message);
    let request: Value =
        serde_json::from_slice(body).map_err(|_| invalid("The request body is not JSON."))?;
    let fields = request
        .as_object()
        .ok_or_else(|| invalid("An embeddings request is a JSON object."))?;
    let mut found = Found::default();
    let asked = get(fields, "model").and_then(Value::as_str);
    if asked.is_none() {
        found.invalid("model", "An embeddings request names a model.");
    }
    only(&mut found, fields, EMBEDDINGS_FIELDS, "");
    let inputs = match get(fields, "input") {
        Some(Value::String(_)) => 1,
        Some(Value::Array(items)) if !items.is_empty() && items.iter().all(Value::is_string) => {
            items.len()
        }
        // Token arrays: text only (04 §4.6).
        Some(Value::Array(items))
            if !items.is_empty() && items.iter().all(|i| i.is_number() || i.is_array()) =>
        {
            found.unsupported("input");
            0
        }
        _ => {
            found.invalid("input", "input is a text or an array of texts.");
            0
        }
    };
    let base64 = match get(fields, "encoding_format").map(Value::as_str) {
        None | Some(Some("float")) => false,
        Some(Some("base64")) => true,
        Some(_) => {
            found.invalid("encoding_format", "encoding_format is float or base64.");
            false
        }
    };
    let dimensions = get(fields, "dimensions").map(Value::as_u64);
    if matches!(dimensions, Some(None | Some(0))) {
        found.invalid("dimensions", "dimensions is a whole number of at least 1.");
    }
    if let Some(error) = found.invalid.take() {
        return Err(error);
    }
    let asked = asked.unwrap_or_default();
    let resolved = resolve(
        grant,
        asked,
        |kind| kind == "embeddings",
        "That capability is not for embeddings.",
    )?;
    let model = resolved.model(asked, has_model)?;
    if let Some(error) = found.unsupported.take() {
        return Err(error);
    }
    Ok(EmbeddingsPlan {
        capability: resolved.capability.id.clone(),
        model: model.clone(),
        base64,
        dimensions: dimensions.flatten(),
        inputs,
        request: json!({ "model": model, "input": fields["input"], "encoding_format": "float" }),
    })
}

/// An embeddings answer as the app gets it: one vector for each text, in order, all of one
/// size. `Ok(Err(_))` is the app's error: it asked for a size the model doesn't have.
pub fn embeddings(
    answer: &Value,
    plan: &EmbeddingsPlan,
) -> Result<Result<Value, ApiError>, BadAnswer> {
    let items = answer["data"]
        .as_array()
        .filter(|items| items.len() == plan.inputs)
        .ok_or(BadAnswer("does not have one embedding for each text"))?;
    let mut vectors: Vec<Vec<f32>> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        if item["index"].as_u64().is_some_and(|i| i != index as u64) {
            return Err(BadAnswer("has its embeddings out of order"));
        }
        let vector: Option<Vec<f32>> = item["embedding"].as_array().and_then(|numbers| {
            numbers
                .iter()
                .map(|n| n.as_f64().map(|n| n as f32).filter(|n| n.is_finite()))
                .collect()
        });
        match vector {
            Some(vector) if !vector.is_empty() => vectors.push(vector),
            _ => return Err(BadAnswer("has an embedding that is not a list of numbers")),
        }
    }
    let size = vectors[0].len();
    if vectors.iter().any(|v| v.len() != size) {
        return Err(BadAnswer("has embeddings of different sizes"));
    }
    if plan.dimensions.is_some_and(|asked| asked != size as u64) {
        return Ok(Err(ApiError::new(
            ErrorType::UnsupportedParameter,
            "This host serves only the model's own embedding size.",
        )
        .with_param("dimensions")));
    }
    let data: Vec<Value> = vectors
        .iter()
        .enumerate()
        .map(|(index, vector)| {
            let embedding = if plan.base64 {
                // OpenAI's form: the numbers as little-endian 32-bit floats.
                let bytes: Vec<u8> = vector.iter().flat_map(|n| n.to_le_bytes()).collect();
                json!(base64::engine::general_purpose::STANDARD.encode(bytes))
            } else {
                json!(vector)
            };
            json!({ "object": "embedding", "index": index, "embedding": embedding })
        })
        .collect();
    let mut out = json!({ "object": "list", "model": plan.model, "data": data });
    let count = |name: &str| answer["usage"][name].as_u64();
    if let (Some(prompt), Some(total)) = (count("prompt_tokens"), count("total_tokens")) {
        out["usage"] = json!({ "prompt_tokens": prompt, "total_tokens": total });
    }
    Ok(Ok(out))
}

/// The fields of a usage object, if all three counts are there.
fn usage(value: &Value) -> Option<Value> {
    let count = |name: &str| value[name].as_u64();
    Some(json!({
        "prompt_tokens": count("prompt_tokens")?,
        "completion_tokens": count("completion_tokens")?,
        "total_tokens": count("total_tokens")?,
    }))
}

/// A model's tool calls with only the fields the API defines. `None` if there are none.
fn tool_calls(from: &Value) -> Option<Value> {
    let calls: Vec<Value> = from
        .as_array()?
        .iter()
        .map(|call| {
            let mut out = Map::new();
            // `index` is in a streamed call only.
            if call["index"].is_u64() {
                out.insert("index".into(), call["index"].clone());
            }
            for name in ["id", "type"] {
                if call[name].is_string() {
                    out.insert(name.into(), call[name].clone());
                }
            }
            let mut function = Map::new();
            for name in ["name", "arguments"] {
                if call["function"][name].is_string() {
                    function.insert(name.into(), call["function"][name].clone());
                }
            }
            out.insert("function".into(), Value::Object(function));
            Value::Object(out)
        })
        .collect();
    (!calls.is_empty()).then_some(Value::Array(calls))
}

fn finish_reason(choice: &Value) -> Option<Value> {
    match choice["finish_reason"].as_str() {
        Some(reason @ ("stop" | "length" | "tool_calls" | "content_filter")) => Some(json!(reason)),
        _ => None,
    }
}

/// What a model server answered that this host can't pass on.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the model server's answer {0}")]
pub struct BadAnswer(pub &'static str);

/// A whole answer as the app gets it (04 §4.5): only the fields the API defines, with
/// `model` the id that ran, and the host's own `id` and time. Whatever else the model server adds stays on the host.
pub fn completion(answer: &Value, model: &str, id: &str, now: u64) -> Result<Value, BadAnswer> {
    let choice = &answer["choices"][0];
    let message = &choice["message"];
    let mut out = json!({ "role": "assistant", "content": message["content"] });
    if !message["content"].is_string() && !message["content"].is_null() {
        return Err(BadAnswer("has a message whose content is not text"));
    }
    if let Some(calls) = tool_calls(&message["tool_calls"]) {
        out["tool_calls"] = calls;
    } else if !message["content"].is_string() {
        return Err(BadAnswer("has a message with no content"));
    }
    Ok(json!({
        "id": id,
        "object": "chat.completion",
        "created": now,
        "model": model,
        "choices": [{
            "index": 0,
            "message": out,
            "finish_reason": finish_reason(choice).ok_or(BadAnswer("has no finish_reason"))?,
        }],
        "usage": usage(&answer["usage"]).ok_or(BadAnswer("has no usage counts"))?,
    }))
}

/// Turns a model server's chunks into the app's (04 §4.5): `id` and `created` the same in
/// every chunk, `model` the id that ran, and only the fields the API defines.
pub struct Chunks {
    model: String,
    id: String,
    created: u64,
}

impl Chunks {
    pub fn new(model: &str, id: &str, now: u64) -> Self {
        Self {
            model: model.to_owned(),
            id: id.to_owned(),
            created: now,
        }
    }

    pub fn next(&mut self, chunk: &Value) -> Value {
        let choices: Vec<Value> = chunk["choices"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|choice| choice["index"].as_u64().unwrap_or(0) == 0)
            .map(|choice| {
                let from = &choice["delta"];
                let mut delta = Map::new();
                if from["role"] == "assistant" {
                    delta.insert("role".into(), json!("assistant"));
                }
                if from["content"].is_string() {
                    delta.insert("content".into(), from["content"].clone());
                }
                if let Some(calls) = tool_calls(&from["tool_calls"]) {
                    delta.insert("tool_calls".into(), calls);
                }
                json!({ "index": 0, "delta": delta, "finish_reason": finish_reason(choice) })
            })
            .collect();
        json!({
            "id": self.id,
            "object": "chat.completion.chunk",
            "created": self.created,
            "model": self.model,
            "choices": choices,
            "usage": usage(&chunk["usage"]),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn features_list_the_optional_fields_the_checks_accept() {
        let (chat, embeddings) = optional_fields();
        for f in ["model", "messages", "user", "metadata", "store"] {
            assert!(
                !chat.contains(&f),
                "{f} is required or ignored, not optional"
            );
        }
        assert!(chat.iter().all(|f| CHAT_FIELDS.contains(f)));
        assert_eq!(chat.len(), CHAT_FIELDS.len() - 5);
        assert_eq!(embeddings, ["encoding_format", "dimensions"]);
    }
    use crate::host::{GrantCapability, Limits};

    fn grant() -> Grant {
        let capability = |id: &str, kind: &str, models: &[&str]| GrantCapability {
            id: id.into(),
            kind: kind.into(),
            models: models.iter().map(|m| (*m).to_owned()).collect(),
        };
        Grant {
            grant_id: "g".into(),
            app_id: "00".repeat(32),
            manifest: json!({ "capabilities": [
                { "id": "main", "type": "chat", "constraints": { "tool_calls": true, "json_output": true } },
                { "id": "plain", "type": "chat" },
                { "id": "unbound", "type": "chat" },
                { "id": "refused", "type": "chat" },
                { "id": "embed", "type": "embeddings" },
            ]}),
            capabilities: vec![
                capability("main", "chat", &["m1", "m2"]),
                capability("plain", "chat", &["m3"]),
                capability("unbound", "chat", &[]),
                capability("embed", "embeddings", &["e1"]),
            ],
            limits: Limits::default(),
            created_at: 0,
            expires_at: None,
        }
    }

    fn ask(body: Value) -> Result<ChatPlan, ApiError> {
        plan(body.to_string().as_bytes(), &grant(), &|_| true)
    }

    fn body(model: &str) -> Value {
        json!({ "model": model, "messages": [{ "role": "user", "content": "Hi." }] })
    }

    fn refused(body: Value) -> (ErrorType, Option<String>) {
        let error = ask(body).unwrap_err();
        (error.kind, error.param)
    }

    #[test]
    fn only_a_bound_model_the_host_still_has_is_used() {
        let ask = |model: &str, has: &dyn Fn(&str) -> bool| {
            plan(body(model).to_string().as_bytes(), &grant(), has)
        };
        // The first bound model is gone: the capability's next one serves.
        assert_eq!(ask("main", &|id| id != "m1").unwrap().model, "m2");
        for model in ["main", "m1"] {
            let error = ask(model, &|id| id == "m3").unwrap_err();
            assert_eq!(error.kind, ErrorType::CapabilityMissing, "{model}");
        }
    }

    #[test]
    fn values_of_the_wrong_type_are_refused_by_path() {
        let with = |name: &str, value: Value| {
            let mut body = body("main");
            body[name] = value;
            refused(body)
        };
        let invalid = |param: &str| (ErrorType::InvalidRequest, Some(param.to_owned()));
        assert_eq!(
            with("tool_choice", json!("anything")),
            invalid("tool_choice")
        );
        assert_eq!(
            with(
                "tool_choice",
                json!({ "type": "function", "function": { "name": 1 } })
            ),
            invalid("tool_choice")
        );
        let tool = |function: Value| json!([{ "type": "function", "function": function }]);
        assert_eq!(
            with("tools", tool(json!({ "name": "f", "strict": "yes" }))),
            invalid("tools[0].function.strict")
        );
        assert_eq!(
            with("tools", tool(json!({ "name": "f", "description": 1 }))),
            invalid("tools[0].function.description")
        );
        assert_eq!(
            with(
                "response_format",
                json!({ "type": "text", "json_schema": { "name": "s" } })
            ),
            invalid("response_format.json_schema")
        );
        let mut calls = body("main");
        calls["messages"] = json!([
            { "role": "user", "content": "Hi." },
            { "role": "assistant", "tool_calls": [
                { "id": 7, "type": "function", "function": { "name": "f", "arguments": {} } }
            ]},
        ]);
        let error = ask(calls).unwrap_err();
        assert_eq!(error.kind, ErrorType::InvalidRequest);
        assert_eq!(error.param.as_deref(), Some("messages[1].tool_calls[0].id"));
        assert!(ask(body("main")).is_ok());
    }

    #[test]
    fn a_capability_id_or_a_bound_model_id_names_the_model() {
        let by_capability = ask(body("main")).unwrap();
        assert_eq!(
            (
                by_capability.capability.as_str(),
                by_capability.model.as_str()
            ),
            ("main", "m1")
        );
        let by_model = ask(body("m2")).unwrap();
        assert_eq!(
            (by_model.capability.as_str(), by_model.model.as_str()),
            ("main", "m2")
        );
        assert_eq!(by_model.request["model"], "m2");
        assert!(!by_model.stream);
    }

    #[test]
    fn what_the_model_server_gets_has_no_ignored_fields_and_no_nulls() {
        let mut request = body("main");
        request["user"] = json!("someone");
        request["metadata"] = json!({ "k": "v" });
        request["store"] = json!(true);
        request["n"] = json!(1);
        request["stream"] = json!(true);
        request["temperature"] = Value::Null;
        request["messages"] = json!([
            { "role": "developer", "content": "Be brief.", "name": null },
            { "role": "assistant", "content": "Hello.", "refusal": null },
            { "role": "user", "content": [{ "type": "text", "text": "Again.", "x": null }] },
        ]);
        let planned = ask(request).unwrap();
        assert!(planned.stream);
        assert_eq!(
            planned.request,
            json!({ "model": "m1", "stream": true, "messages": [
                { "role": "system", "content": "Be brief." },
                { "role": "assistant", "content": "Hello." },
                { "role": "user", "content": [{ "type": "text", "text": "Again." }] },
            ]})
        );
    }

    #[test]
    fn the_first_failing_check_is_answered() {
        use ErrorType::{CapabilityMissing, InvalidRequest, OutsideGrant, UnsupportedParameter};
        let with = |model: &str, name: &str, value: Value| {
            let mut request = body(model);
            request[name] = value;
            request
        };
        assert_eq!(
            plan(b"{\"model\": ", &grant(), &|_| true).unwrap_err().kind,
            InvalidRequest
        );
        assert_eq!(refused(json!({ "model": "main" })).0, InvalidRequest);
        assert_eq!(refused(json!({ "messages": [] })).0, InvalidRequest);
        // Invalid before outside the grant, and that before an unsupported field.
        assert_eq!(
            refused(with("nothing", "stream", json!("yes"))).0,
            InvalidRequest
        );
        assert_eq!(
            refused(with("nothing", "logprobs", json!(true))).0,
            OutsideGrant
        );
        assert_eq!(
            refused(with("refused", "logprobs", json!(true))).0,
            OutsideGrant
        );
        assert_eq!(refused(body("embed")).0, OutsideGrant);
        assert_eq!(refused(body("e1")).0, OutsideGrant);
        // A constraint the grant lacks, before a missing model and an unsupported field.
        assert_eq!(
            refused(with(
                "plain",
                "tools",
                json!([{ "type": "function", "function": { "name": "f" } }])
            )),
            (OutsideGrant, Some("tools".into()))
        );
        assert_eq!(
            refused(with(
                "plain",
                "response_format",
                json!({ "type": "json_object" })
            )),
            (OutsideGrant, Some("response_format".into()))
        );
        assert!(ask(with("plain", "response_format", json!({ "type": "text" }))).is_ok());
        assert_eq!(
            refused(with("unbound", "logprobs", json!(true))).0,
            CapabilityMissing
        );
        assert_eq!(
            refused(with("main", "logprobs", json!(true))),
            (UnsupportedParameter, Some("logprobs".into()))
        );
        assert_eq!(
            refused(with("main", "n", json!(2))),
            (UnsupportedParameter, Some("n".into()))
        );
    }

    #[test]
    fn unknown_fields_are_named_by_their_path_and_app_data_is_left_alone() {
        let unsupported = |request: Value| {
            let (kind, param) = refused(request);
            assert_eq!(kind, ErrorType::UnsupportedParameter);
            param.unwrap()
        };
        let mut request = body("main");
        request["messages"][0]["x"] = json!(1);
        assert_eq!(unsupported(request), "messages[0].x");
        let mut request = body("main");
        request["messages"][0]["content"] = json!([{ "type": "text", "text": "a", "x": 1 }]);
        assert_eq!(unsupported(request), "messages[0].content[0].x");
        let mut request = body("main");
        request["stream_options"] = json!({ "include_usage": true, "x": 1 });
        assert_eq!(unsupported(request), "stream_options.x");
        let mut request = body("main");
        request["tools"] = json!([{ "type": "function", "function": { "name": "f", "x": 1 } }]);
        assert_eq!(unsupported(request), "tools[0].function.x");

        let mut request = body("main");
        request["messages"] = json!([{ "role": "assistant", "content": null, "tool_calls": [
            { "id": "c1", "type": "function", "function": { "name": "f", "arguments": "{}", "x": 1 } }] }]);
        assert_eq!(unsupported(request), "messages[0].tool_calls[0].function.x");

        let schema = json!({ "type": "object", "x-anything": { "y": 1 } });
        let mut request = body("main");
        request["tools"] =
            json!([{ "type": "function", "function": { "name": "f", "parameters": schema } }]);
        request["response_format"] =
            json!({ "type": "json_schema", "json_schema": { "name": "a", "schema": schema } });
        let planned = ask(request).unwrap();
        assert_eq!(
            planned.request["tools"][0]["function"]["parameters"],
            schema
        );
    }

    #[test]
    fn images_need_a_vision_capability_and_are_never_fetched() {
        let image = |url: &str| {
            let mut request = body("main");
            request["messages"][0]["content"] =
                json!([{ "type": "image_url", "image_url": { "url": url } }]);
            request
        };
        let error = ask(image("data:image/png;base64,AAAA")).unwrap_err();
        assert_eq!(error.kind, ErrorType::OutsideGrant);
        assert_eq!(
            error.oml["capability"],
            json!({ "id": "main", "type": "chat" })
        );
        // Outside the grant comes first; a vision capability would get the next answer.
        let mut vision = grant();
        vision.capabilities[0].kind = "vision".into();
        let remote = plan(
            image("https://example.com/a.png").to_string().as_bytes(),
            &vision,
            &|_| true,
        );
        assert_eq!(remote.unwrap_err().kind, ErrorType::UnsupportedParameter);
        assert!(
            plan(
                image("data:image/png;base64,AAAA").to_string().as_bytes(),
                &vision,
                &|_| true,
            )
            .is_ok()
        );
    }

    #[test]
    fn embeddings_are_checked_like_chat_and_answered_in_the_form_asked_for() {
        let ask = |body: Value| plan_embeddings(body.to_string().as_bytes(), &grant(), &|_| true);
        let kind = |body: Value| {
            let error = ask(body).unwrap_err();
            (error.kind, error.param)
        };
        use ErrorType::{InvalidRequest, OutsideGrant, UnsupportedParameter};
        let planned = ask(json!({ "model": "embed", "input": ["a", "b"] })).unwrap();
        assert_eq!(
            (planned.model.as_str(), planned.inputs, planned.base64),
            ("e1", 2, false)
        );
        assert_eq!(
            planned.request,
            json!({ "model": "e1", "input": ["a", "b"], "encoding_format": "float" })
        );
        assert!(ask(json!({ "model": "e1", "input": "a", "dimensions": null })).is_ok());
        assert_eq!(kind(json!({ "model": "embed" })).0, InvalidRequest);
        assert_eq!(
            kind(json!({ "model": "embed", "input": [] })).0,
            InvalidRequest
        );
        assert_eq!(
            kind(json!({ "model": "embed", "input": "a", "dimensions": 0 })).0,
            InvalidRequest
        );
        // A chat capability, a chat model and an unknown model are outside the grant.
        for model in ["main", "m1", "nothing"] {
            assert_eq!(
                kind(json!({ "model": model, "input": "a", "x": 1 })).0,
                OutsideGrant
            );
        }
        assert_eq!(
            kind(json!({ "model": "embed", "input": [[1, 2, 3]] })),
            (UnsupportedParameter, Some("input".into()))
        );
        assert_eq!(
            kind(json!({ "model": "embed", "input": "a", "user": "someone" })),
            (UnsupportedParameter, Some("user".into()))
        );

        let from_server = json!({ "object": "list", "model": "file.gguf", "extra": 1,
            "data": [{ "index": 0, "embedding": [0.5, -1.0] }, { "index": 1, "embedding": [2.0, 0.0] }],
            "usage": { "prompt_tokens": 2, "total_tokens": 2 } });
        assert_eq!(
            embeddings(&from_server, &planned).unwrap().unwrap(),
            json!({ "object": "list", "model": "e1",
                "data": [{ "object": "embedding", "index": 0, "embedding": [0.5, -1.0] },
                    { "object": "embedding", "index": 1, "embedding": [2.0, 0.0] }],
                "usage": { "prompt_tokens": 2, "total_tokens": 2 } })
        );
        let coded = EmbeddingsPlan {
            base64: true,
            ..planned.clone()
        };
        let answer = embeddings(&from_server, &coded).unwrap().unwrap();
        // 0.5 and -1.0 as little-endian 32-bit floats.
        assert_eq!(answer["data"][0]["embedding"], "AAAAPwAAgL8=");
        // Only the model's own size.
        let sized = |dimensions| EmbeddingsPlan {
            dimensions: Some(dimensions),
            ..planned.clone()
        };
        assert!(embeddings(&from_server, &sized(2)).unwrap().is_ok());
        let error = embeddings(&from_server, &sized(3)).unwrap().unwrap_err();
        assert_eq!(
            (error.kind, error.param),
            (UnsupportedParameter, Some("dimensions".into()))
        );
        let one = EmbeddingsPlan {
            inputs: 1,
            ..planned
        };
        assert!(embeddings(&from_server, &one).is_err());
    }

    #[test]
    fn answers_keep_only_what_the_api_defines() {
        let from_server = json!({
            "id": "abc", "object": "chat.completion", "created": 5, "model": "file.gguf",
            "system_fingerprint": "x", "timings": { "path": "/home/someone/model.gguf" },
            "choices": [{ "index": 0, "finish_reason": "stop", "logprobs": null,
                "message": { "role": "assistant", "content": "Hello.", "reasoning": "…" } }],
            "usage": { "prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5, "extra": 1 },
        });
        assert_eq!(
            completion(&from_server, "m1", "host-id", 9).unwrap(),
            json!({ "id": "host-id", "object": "chat.completion", "created": 9, "model": "m1",
                "choices": [{ "index": 0, "finish_reason": "stop",
                    "message": { "role": "assistant", "content": "Hello." } }],
                "usage": { "prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5 } })
        );
        let mut no_usage = from_server.clone();
        no_usage["usage"] = Value::Null;
        assert_eq!(
            completion(&no_usage, "m1", "host-id", 9),
            Err(BadAnswer("has no usage counts"))
        );

        let mut called = from_server.clone();
        called["choices"][0]["message"] = json!({ "role": "assistant", "content": null,
            "tool_calls": [{ "id": "c1", "type": "function", "secret": "x",
                "function": { "name": "f", "arguments": "{}", "path": "/home/someone" } }] });
        assert_eq!(
            completion(&called, "m1", "host-id", 9).unwrap()["choices"][0]["message"]["tool_calls"],
            json!([{ "id": "c1", "type": "function", "function": { "name": "f", "arguments": "{}" } }])
        );

        let mut chunks = Chunks::new("m1", "host-id", 9);
        let first = chunks.next(&json!({ "id": "a", "created": 1, "model": "file.gguf",
            "choices": [{ "index": 0, "delta": { "role": "assistant", "content": "He" } }] }));
        assert_eq!(
            first,
            json!({ "id": "host-id", "object": "chat.completion.chunk", "created": 9, "model": "m1",
                "choices": [{ "index": 0, "delta": { "role": "assistant", "content": "He" },
                    "finish_reason": null }], "usage": null })
        );
        let last = chunks.next(&json!({ "id": "other", "choices": [],
            "usage": { "prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5 } }));
        assert_eq!(last["id"], "host-id");
        assert_eq!(last["choices"], json!([]));
        assert_eq!(last["usage"]["total_tokens"], 5);
    }
}
