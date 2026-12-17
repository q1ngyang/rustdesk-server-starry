//! Negotiated operations extension. Credentials, sample sequence and the
//! authority to admit traffic remain in the existing Fleet reporter.
use super::*;
pub(super) const HEADER: &str = "X-Starry-Fleet-Ops";
pub(super) const DOMAIN: &[u8] = b"starry-fleet/v2/report\n";

pub(super) fn backend() -> &'static str {
    match env::var("STARRY_FLEET_UPGRADE_BACKEND").as_deref() {
        Ok("external_image") => "external_image",
        #[cfg(target_os = "linux")]
        Ok("approved_worker") | Err(env::VarError::NotPresent)
            if management::allowed("upgrade") =>
        {
            "approved_worker"
        }
        _ => "none",
    }
}

fn image_digest() -> Option<String> {
    parse_digest(env::var("STARRY_FLEET_IMAGE_DIGEST").ok()?)
}

fn parse_digest(raw: String) -> Option<String> {
    let h = raw.strip_prefix("sha256:")?;
    (h.len() == 64
        && h.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()))
    .then_some(raw)
}

pub(super) struct Preflight {
    pub(super) version: String,
    pub(super) process: String,
    pub(super) digest: String,
    pub(super) until: i64,
    pub(super) deadline: u64,
}

impl Reporter {
    pub(super) fn operations(&self, body: &Value) -> Value {
        let m = &self.state.management;
        let mut out = json!({"supervisor_version":version(),"upgrade_backend":backend(),
            "selected_release":if m.selected.is_empty(){"installed"}else{m.selected.as_str()},
            "recovery":if m.recovery.is_empty(){"NONE"}else{m.recovery.as_str()}});
        if let Some(d) = image_digest() {
            out["image_digest"] = json!(d);
        }
        if body["sample"]["online"] == true {
            out["worker_version"] = body["version"].clone();
            out["process_id"] = body["sample"]["process_id"].clone();
        }
        if let Some(detail) = &m.detail {
            out["receipt"] = detail.clone();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deployment_digest_is_optional_and_never_a_tag() {
        let valid = format!("sha256:{}", "ab".repeat(32));
        assert_eq!(parse_digest(valid.clone()), Some(valid.clone()));
        for v in [
            "stable".to_string(),
            valid.to_uppercase(),
            format!("image@{valid}"),
            valid + "0",
        ] {
            assert!(parse_digest(v).is_none());
        }
    }
    #[test]
    fn signature_domains_are_disjoint() {
        assert_ne!(DOMAIN, REPORT);
        assert_eq!(DOMAIN, b"starry-fleet/v2/report\n");
    }
}
