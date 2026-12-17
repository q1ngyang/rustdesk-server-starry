use super::*;
use axum::http::Uri;
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use std::fmt;

// Reject duplicates before materializing the JSON object for local IPC.
struct Unique;
impl<'de> serde::Deserialize<'de> for Unique {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Self)
    }
}
impl<'de> Visitor<'de> for Unique {
    type Value = Self;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("unique keys and integer values")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self, M::Error> {
        let mut keys = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !keys.insert(key) {
                return Err(de::Error::custom("duplicate key"));
            }
            map.next_value::<Self>()?;
        }
        Ok(Self)
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self, S::Error> {
        while seq.next_element::<Self>()?.is_some() {}
        Ok(Self)
    }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<Self, E> {
        Ok(Self)
    }
    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self, E> {
        Ok(Self)
    }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self, E> {
        Ok(Self)
    }
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self, E> {
        Ok(Self)
    }
}

pub(super) async fn dispatch(
    Extension(state): Extension<Arc<AgentState>>,
    Extension(certificate): Extension<ClientCertificate>,
    headers: HeaderMap,
    uri: Uri,
    RawBody(mut body): RawBody<Body>,
) -> Result<Json<Value>, ApiProblem> {
    let id = request_id(&headers);
    let err = |status, code: &str| {
        ApiProblem::new(
            status,
            code,
            "Fleet v2 request rejected.",
            status == 503,
            id.clone(),
        )
    };
    let (scope, method) = match uri.path() {
        "/control/v2/fleet/capabilities" => ("starry.control.read", "fleet2.capabilities"),
        "/control/v2/fleet/operations/capabilities" => ("starry.control.read", "fleet2.operations"),
        "/control/v2/fleet/relays" if state.fleet_sync_enabled => {
            ("starry.relay.read", "fleet2.relays")
        }
        "/control/v2/fleet/decisions" => ("starry.relay.read", "fleet2.decisions"),
        "/control/v2/allocations:simulate" => ("starry.relay.simulate", "fleet2.simulate"),
        "/control/v2/fleet:validate" if state.fleet_sync_enabled => {
            ("starry.fleet.sync", "fleet2.validate")
        }
        "/control/v2/fleet:sync" if state.fleet_sync_enabled => {
            ("starry.fleet.sync", "fleet2.sync")
        }
        _ => return Err(err(404, "REQUEST_INVALID")),
    };
    authorize(&state, &certificate, &headers, scope, &id)?;
    let invalid = || err(400, "REQUEST_INVALID");
    let mut input = json!({});
    if method == "fleet2.decisions" {
        for (k, v) in url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()) {
            if input.get(k.as_ref()).is_some() {
                return Err(invalid());
            }
            match k.as_ref() {
                "limit" => input["limit"] = json!(v.parse::<u64>().map_err(|_| invalid())?),
                "decision_id" if uuid::Uuid::parse_str(&v).is_ok() => {
                    input["decision_id"] = json!(v)
                }
                _ => return Err(invalid()),
            }
        }
    } else if uri.query().is_some() {
        return Err(invalid());
    }
    if !matches!(
        method,
        "fleet2.capabilities" | "fleet2.decisions" | "fleet2.operations" | "fleet2.relays"
    ) {
        let length = headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()?.parse::<usize>().ok())
            .ok_or_else(|| err(411, "LENGTH_REQUIRED"))?;
        if length > 1048576 {
            return Err(err(413, "CONFIG_TOO_LARGE"));
        }
        if !headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                v.split(';')
                    .next()
                    .unwrap()
                    .trim()
                    .eq_ignore_ascii_case("application/json")
            })
        {
            return Err(invalid());
        }
        let mut bytes = Vec::with_capacity(length);
        while let Some(data) = body.data().await {
            let data = data.map_err(|_| invalid())?;
            if bytes.len() + data.len() > length {
                return Err(invalid());
            }
            bytes.extend_from_slice(&data);
        }
        if bytes.len() != length || serde_json::from_slice::<Unique>(&bytes).is_err() {
            return Err(invalid());
        }
        input = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if !input["center_id"].is_string() {
            return Err(invalid());
        }
        if input["center_id"] != state.instance_id {
            return Err(err(409, "FLEET_CONFLICT"));
        }
    }
    let result = local_client::call(
        state.local_address,
        &id,
        method,
        json!({"center":state.instance_id,"enabled":state.fleet_sync_enabled,"input":input}),
    )
    .await
    .map_err(|e| match e.code.as_str() {
        "METHOD_NOT_FOUND" | "METHOD_UNSUPPORTED" | "REQUEST_INVALID" => {
            err(404, "FIELD_UNSUPPORTED")
        }
        _ => ApiProblem::from_agent(e, id.clone()),
    })?;
    if let Some(code) = result["problem"].as_str() {
        let status = match code {
            "FLEET_CONFLICT" | "REVISION_CONFLICT" | "SNAPSHOT_CHANGED" => 409,
            "REQUEST_INVALID" => 400,
            "CONFIG_TOO_LARGE" => 413,
            "FLEET_UNAVAILABLE" => 503,
            _ => 422,
        };
        let mut field = json!({"code":code,"path":result["path"]});
        if code == "GEO_DB_MISSING" {
            field["database"] = json!(
                match result["path"].as_str().unwrap_or("").rsplit('/').next() {
                    Some("city_id") => "city",
                    Some("country" | "continent") => "country",
                    _ => "asn",
                }
            );
        }
        return Err(err(status, code).with_errors(vec![field]));
    }
    if result["center_id"] != state.instance_id {
        return Err(err(502, "LOCAL_CONTROL_PROTOCOL_ERROR"));
    }
    Ok(Json(result))
}
