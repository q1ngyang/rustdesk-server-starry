use super::*;

pub(super) type Failure = (&'static str, String);
pub(super) type Check<T> = Result<T, Failure>;
fn bad(path: &str) -> Failure {
    ("POLICY_INVALID", path.to_owned())
}
fn valid_id(x: &str) -> bool {
    (1..=64).contains(&x.len())
        && x.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}
fn unique<T: Eq + std::hash::Hash>(a: &[T]) -> bool {
    a.iter().collect::<HashSet<_>>().len() == a.len()
}
fn action(s: &str) -> bool {
    matches!(s, "stop" | "auto" | "static" | "auto_static")
}
fn iso(s: &str) -> bool {
    const COUNTRIES:&str="AD AE AF AG AI AL AM AO AQ AR AS AT AU AW AX AZ BA BB BD BE BF BG BH BI BJ BL BM BN BO BQ BR BS BT BV BW BY BZ CA CC CD CF CG CH CI CK CL CM CN CO CR CU CV CW CX CY CZ DE DJ DK DM DO DZ EC EE EG EH ER ES ET FI FJ FK FM FO FR GA GB GD GE GF GG GH GI GL GM GN GP GQ GR GS GT GU GW GY HK HM HN HR HT HU ID IE IL IM IN IO IQ IR IS IT JE JM JO JP KE KG KH KI KM KN KP KR KW KY KZ LA LB LC LI LK LR LS LT LU LV LY MA MC MD ME MF MG MH MK ML MM MN MO MP MQ MR MS MT MU MV MW MX MY MZ NA NC NE NF NG NI NL NO NP NR NU NZ OM PA PE PF PG PH PK PL PM PN PR PS PT PW PY QA RE RO RS RU RW SA SB SC SD SE SG SH SI SJ SK SL SM SN SO SR SS ST SV SX SY SZ TC TD TF TG TH TJ TK TL TM TN TO TR TT TV TW TZ UA UG UM US UY UZ VA VC VE VG VI VN VU WF WS YE YT ZA ZM ZW";
    COUNTRIES.split_whitespace().any(|c| s == c)
}
fn continent(x: &str) -> bool {
    matches!(x, "AF" | "AN" | "AS" | "EU" | "NA" | "OC" | "SA")
}
fn numbers(ns: &[u32]) -> bool {
    !ns.contains(&0) && unique(ns)
}
pub(super) fn facts(f: &Facts, path: &str) -> Check<()> {
    for (k, ok) in [
        ("country", f.country.as_deref().is_none_or(iso)),
        ("continent", f.continent.as_deref().is_none_or(continent)),
        ("city_id", f.city_id != Some(0)),
        ("asn", f.asn != Some(0)),
        (
            "org",
            f.org
                .as_ref()
                .is_none_or(|o| o.len() <= 256 && !norm(o).is_empty()),
        ),
    ] {
        if !ok {
            return Err(bad(&format!("{path}/{k}")));
        }
    }
    Ok(())
}
pub(super) fn strict(value: &Value, path: &str) -> Check<()> {
    match value {
        Value::Null => return Err(bad(path)),
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                strict(item, &format!("{path}/{i}"))?
            }
        }
        Value::Object(obj) => {
            for (k, item) in obj {
                strict(
                    item,
                    &format!("{path}/{}", k.replace('~', "~0").replace('/', "~1")),
                )?
            }
        }
        _ => (),
    }
    Ok(())
}
pub(super) fn parse(mut v: Value) -> Check<(Snapshot, Config)> {
    strict(&v, "")?;
    let obj = v.as_object_mut().ok_or_else(|| bad(""))?;
    if obj.contains_key("geo") {
        return Err(("FIELD_UNSUPPORTED", "/geo".into()));
    }
    let policy = obj.remove("policy").ok_or_else(|| bad("/policy"))?;
    if serde_json::to_vec(&policy).unwrap().len() > 60000 {
        return Err(("CONFIG_TOO_LARGE", "/policy".into()));
    }
    let base_revision = obj
        .remove("base_revision")
        .and_then(|n| n.as_u64())
        .ok_or_else(|| bad("/base_revision"))?;
    let mut sites = BTreeMap::new();
    for (i, m) in obj
        .get_mut("members")
        .and_then(|m| m.as_array_mut())
        .ok_or_else(|| bad("/members"))?
        .iter_mut()
        .enumerate()
    {
        let path = format!("/members/{i}");
        let id = m["id"].as_str().ok_or_else(|| bad(&path))?.to_owned();
        let site: Site = serde_json::from_value(
            m.as_object_mut()
                .unwrap()
                .remove("site")
                .unwrap_or(json!({})),
        )
        .map_err(|_| bad(&format!("{path}/site")))?;
        facts(
            &Facts {
                continent: site.continent.clone(),
                country: site.country.clone(),
                city_id: site.city_id,
                ..Default::default()
            },
            &format!("{path}/site"),
        )?;
        if !numbers(&site.asns) {
            return Err(bad(&format!("{path}/site/asns")));
        }
        if sites.insert(id, site).is_some() {
            return Err(bad(&format!("{path}/id")));
        }
    }
    let policy: Policy =
        serde_json::from_value(policy).map_err(|_| ("FIELD_UNSUPPORTED", "/policy".into()))?;
    let s: Snapshot =
        serde_json::from_value(v).map_err(|_| ("FIELD_UNSUPPORTED", "/members".into()))?;
    Ok((
        s,
        Config {
            policy,
            base_revision,
            sites,
        },
    ))
}
fn conditions(
    set: &Conditions,
    path: &str,
    providers: &HashSet<&str>,
    site: bool,
    required: &mut BTreeMap<String, String>,
) -> Check<()> {
    if set.is_empty() {
        return Err(bad(path));
    }
    for (k, vs) in set {
        let ptr = format!("{path}/{k}");
        if vs.is_empty() || !unique(vs) {
            return Err(bad(&ptr));
        }
        for v in vs {
            let ok = match k.as_str() {
                "country" => v.as_str().is_some_and(iso),
                "continent" => v.as_str().is_some_and(continent),
                "provider" => v.as_str().is_some_and(|s| providers.contains(s)),
                "asn" | "city_id" => v
                    .as_u64()
                    .is_some_and(|n| (1..=u32::MAX as u64).contains(&n)),
                "org" if !site => v
                    .as_str()
                    .is_some_and(|x| !norm(x).is_empty() && x.len() <= 256),
                _ => return Err(("FIELD_UNSUPPORTED", ptr)),
            };
            if !ok {
                return Err(bad(&ptr));
            }
        }
        if !site {
            required.insert(k.clone(), ptr);
        }
    }
    Ok(())
}

pub(super) fn policy(c: &Config, old: Option<&Config>) -> Check<BTreeMap<String, String>> {
    let p = &c.policy;
    if !action(&p.default) {
        return Err(bad("/policy/default"));
    }
    if p.rules.len() > 128 {
        return Err(bad("/policy/rules"));
    }
    let mut required = BTreeMap::new();
    let mut providers = HashSet::new();
    let mut asns = HashSet::new();
    for (i, g) in p.providers.iter().enumerate() {
        if !valid_id(&g.id) || !providers.insert(g.id.as_str()) {
            return Err(bad(&format!("/policy/providers/{i}/id")));
        }
        if g.asns.is_empty() || !numbers(&g.asns) || !g.asns.iter().all(|n| asns.insert(n)) {
            return Err(bad(&format!("/policy/providers/{i}/asns")));
        }
    }
    for (i, ban) in p.forbid.iter().enumerate() {
        let ptr = format!("/policy/forbid/{i}");
        match (&ban.nodes, &ban.site) {
            (Some(ids), None) if !ids.is_empty() && unique(ids) => {
                if !ids.iter().all(|id| c.sites.contains_key(id)) {
                    return Err(("NODE_REFERENCE_INVALID", format!("{ptr}/nodes")));
                }
            }
            (None, Some(set)) => {
                conditions(set, &format!("{ptr}/site"), &providers, true, &mut required)?
            }
            _ => return Err(bad(&ptr)),
        }
    }
    let mut rules = HashSet::new();
    for (i, r) in p.rules.iter().enumerate() {
        let ptr = format!("/policy/rules/{i}");
        if !valid_id(&r.id) || !rules.insert(&r.id) {
            return Err(bad(&format!("{ptr}/id")));
        }
        if r.name.trim().is_empty() || r.name.chars().any(char::is_control) || r.name.len() > 256 {
            return Err(bad(&format!("{ptr}/name")));
        }
        if !matches!(r.direction.as_str(), "forward" | "bidirectional") {
            return Err(bad(&format!("{ptr}/direction")));
        }
        if !action(&r.on_empty) {
            return Err(bad(&format!("{ptr}/on_empty")));
        }
        let mut guarded = false;
        for (name, side) in [("controller", &r.controller), ("target", &r.target)] {
            for (kind, set) in [("include", &side.include), ("exclude", &side.exclude)] {
                if let Some(v) = set {
                    conditions(
                        v,
                        &format!("{ptr}/{name}/{kind}"),
                        &providers,
                        false,
                        &mut required,
                    )?;
                    guarded = true;
                }
            }
        }
        if (!guarded && r.relations.is_empty()) || !unique(&r.relations) {
            return Err(bad(&format!("{ptr}/relations")));
        }
        for relation in &r.relations {
            let fields: &[&str] = match relation.as_str() {
                "same_country" => &["country"],
                "same_city" => &["country", "city_id"],
                "same_asn" => &["asn"],
                "same_provider" if !providers.is_empty() => &["provider"],
                "same_continent" => &["continent"],
                _ => return Err(bad(&format!("{ptr}/relations"))),
            };
            for f in fields {
                required
                    .entry(f.to_string())
                    .or_insert(format!("{ptr}/relations"));
            }
        }
        let mut ids = HashSet::new();
        if r.groups.is_empty() {
            return Err(bad(&format!("{ptr}/groups")));
        }
        for (j, g) in r.groups.iter().enumerate() {
            let path = format!("{ptr}/groups/{j}");
            if !matches!(g.strategy.as_str(), "priority" | "quality" | "weighted") {
                return Err(bad(&format!("{path}/strategy")));
            }
            if g.nodes.is_empty()
                && !old.is_some_and(|o| {
                    o.policy
                        .rules
                        .iter()
                        .find(|q| q.id == r.id)
                        .is_some_and(|q| {
                            let mut stripped = q.clone();
                            for group in &mut stripped.groups {
                                group.nodes.retain(|id| c.sites.contains_key(id));
                            }
                            stripped == *r
                        })
                })
            {
                return Err(bad(&format!("{path}/nodes")));
            }
            for (n, id) in g.nodes.iter().enumerate() {
                if !c.sites.contains_key(id) || !ids.insert(id) {
                    return Err(("NODE_REFERENCE_INVALID", format!("{path}/nodes/{n}")));
                }
            }
        }
    }
    Ok(required)
}
