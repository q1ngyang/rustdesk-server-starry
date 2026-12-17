//! Two signed messages on the existing native listener. The nonce binds
//! the answer to this centre, generation and polling interval.
use super::*;
use crate::fleet_node::paths::{query, tag, Row};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

struct Assignment {
    at: i64,
    decision: String,
    tags: [String; 2],
    node: String,
    generation: u64,
    geo: String,
    facts: [Facts; 2],
    req: RelayRequirement,
    site: Site,
    providers: String,
    used: bool,
}
static ASSIGNED: OnceLock<Mutex<HashMap<String, Assignment>>> = OnceLock::new();
fn pending() -> &'static Mutex<HashMap<String, Assignment>> {
    ASSIGNED.get_or_init(Default::default)
}
fn index(tags: &[String; 2]) -> String {
    let mut sorted = tags.each_ref();
    sorted.sort();
    digest(format!("{}\n{}", sorted[0], sorted[1]))
}
pub(crate) fn assign(id: &str, address: &str, a: IpAddr, b: IpAddr, req: RelayRequirement) {
    if address.is_empty() || id.is_empty() || id.len() > 128 || CENTER.get().is_none() {
        return;
    }
    let snap = crate::relay_observer::snapshot();
    let (Some(c), Some(s)) = (&snap.fleet.v2, &snap.fleet.snapshot) else {
        return;
    };
    let ts = transports(req);
    let tags = [tag(id, a, ts[0]), tag(id, b, ts[1])];
    let key = index(&tags);
    let f = [Facts::lookup(&snap.geo, a), Facts::lookup(&snap.geo, b)];
    let Some(d) = resolve(&snap, [&f[0], &f[1]], Some([a, b]), req, false, false) else {
        return;
    };
    let Some(m) = s
        .members
        .iter()
        .find(|m| canonical(&m.address) == canonical(address))
    else {
        if d.static_ok && contains_route(&d.routes, address) {
            record(d.explanation, "assigned");
        }
        return;
    };
    if !d.routes.contains(&m.address) {
        return;
    }
    let mut x = d.explanation;
    if tags[0] == tags[1] {
        x["observation"] = json!("role_unknown");
        record(x, "assigned");
        return;
    }
    if x["selection"]["id"] != m.id {
        x["previous_selection"] = x["selection"].clone();
        x["selection"] =
            json!({"kind":"managed","id":m.id,"generation":m.generation,"reason":"client_probe"});
    }
    let Ok(mut map) = pending().lock() else {
        return;
    };
    let at = now();
    map.retain(|_, p| p.at > at - 180000);
    if map.len() >= 4096 || map.contains_key(&key) {
        return;
    }
    let decision = record(x, "assigned");
    map.insert(
        key,
        Assignment {
            at,
            decision,
            tags,
            node: m.id.clone(),
            generation: m.generation,
            site: c.sites[&m.id].clone(),
            providers: digest(serde_json::to_vec(&c.policy.providers).unwrap()),
            geo: snap.geo.geo_id(),
            facts: f,
            req,
            used: false,
        },
    );
}

fn consume(snap: &RelayRuntimeSnapshot, m: &Member, (at, pair): Row) {
    let (Some(c), Some(s)) = (&snap.fleet.v2, &snap.fleet.snapshot) else {
        return;
    };
    let t = now();
    if at > t
        || at < t - 120000
        || pair[0].0 == pair[1].0
        || !s
            .member(&m.id)
            .is_some_and(|active| m.same_identity(active))
    {
        return;
    }
    let key = index(&pair.each_ref().map(|x| x.0.clone()));
    let Ok(mut map) = pending().lock() else {
        return;
    };
    let Some(p) = map.get_mut(&key) else { return };
    if p.used
        || p.node != m.id
        || p.generation != m.generation
        || at < p.at
        || at > p.at + 120000
        || snap.geo.geo_id() != p.geo
        || c.sites.get(&m.id) != Some(&p.site)
        || digest(serde_json::to_vec(&c.policy.providers).unwrap()) != p.providers
        || !snap
            .fleet
            .outcomes
            .get(&m.address)
            .is_some_and(|st| st.reason(p.req).is_none())
    {
        return;
    }
    let sides = p.tags.each_ref().map(|tag| {
        pair.iter()
            .find(|v| &v.0 == tag)
            .and_then(|v| v.1)
            .filter(|r| (1..=60000).contains(r))
    });
    p.used = true;
    let valid = sides.iter().all(Option::is_some);
    if let Ok(mut records) = recent().lock() {
        if let Some(row) = records.iter_mut().find(|r| r["decision_id"] == p.decision) {
            row["stage"] = json!("relaying");
            row["observed_at"] = json!(at);
            row["observation"] = json!(if valid { "paired_sample" } else { "proxy_only" });
        }
    }
    if valid {
        let ts = transports(p.req);
        let [left, right] = sides.map(Option::unwrap);
        paths::feed_pair(s, c, m, &p.facts, ts, &p.geo, at, [left, right]);
    }
}
pub(in crate::fleet) async fn collect(center: &Center, id: &str, m: &Member) -> Option<()> {
    let nonce = base64::encode(sodiumoxide::randombytes::randombytes(32));
    let mut request = query(id, &m.id, m.generation, now(), &nonce);
    request.extend(sign::sign_detached(&request, &center.signing).to_bytes());
    let mut stream = TcpStream::connect(&m.address).await.ok()?;
    let mut frame = (((request.len() as u16) << 2) | 1).to_le_bytes().to_vec();
    frame.extend_from_slice(&request);
    stream.write_all(&frame).await.ok()?;
    let size = stream.read_u16_le().await.ok()?;
    if size & 3 != 1 || !(66..=15000).contains(&(size >> 2)) {
        return None;
    }
    let mut reply = vec![0; usize::from(size >> 2)];
    stream.read_exact(&mut reply).await.ok()?;
    let (body, sig) = reply.split_at(reply.len() - 64);
    request.extend_from_slice(body);
    if !sign::verify_detached(&sign::Signature::from_bytes(sig).ok()?, &request, &m.key()?) {
        return None;
    }
    let rows = serde_json::from_slice::<Vec<Row>>(body).ok()?;
    if !rows.is_empty() && rows.len() <= 96 {
        let snap = crate::relay_observer::snapshot();
        for row in rows {
            consume(&snap, m, row);
        }
    }
    Some(())
}
