//! Calendar projection of the records accepted by the city's own host. As in pol's
//! kinds/events.ts, an edit names the original event, and the signer must have run
//! that event when signing. The host is the authority on its accepted signers.

use super::{ARCHIVE_TYPES, CityEvent, Client, End, get};
use std::collections::{BTreeMap, BTreeSet};
use zu::city::{self, Governance, Invitation, Role, Term};
use zu::{Cid, Query, Record, Value};

/// Same page budget per record type as the venue list. A partial history cannot decide authority.
const MAX_PAGES: usize = 50;
/// JavaScript Date can represent at most 100 million days either side of the epoch.
const MAX_DATE_MS: i64 = 8_640_000_000_000_000;
const EDIT: &str = "ev/edit";
const HOSTS: &str = "ev/hosts";

struct Source<'a> {
    http: &'a Client,
    origin: &'a str,
    did: &'a str,
}

impl Source<'_> {
    async fn read<T>(
        &self,
        ty: &str,
        decode: impl Fn(Record, Option<&Value>) -> Option<T>,
    ) -> Result<Vec<T>, End> {
        let mut query = Query::across(ty, Some(self.did));
        let mut rows = Vec::new();
        for _ in 0..MAX_PAGES {
            let url = query.url(self.origin).map_err(|_| End::Fatal("city.unknown"))?;
            let (held, next) =
                query.read(&get(self.http, &url).await?).map_err(|_| End::Retry("city.busy"))?;
            for record in held.records {
                let body = record.body.and_then(|id| held.bodies.get(&id));
                if let Some(row) = decode(record, body) {
                    rows.push(row);
                }
            }
            let Some(next) = next else { return Ok(rows) };
            query.from = Some(next);
        }
        Err(End::Retry("city.busy"))
    }

    async fn terms(&self) -> Result<Vec<Term>, End> {
        let roles = self.read(city::ROLE_TYPE, |r, body| Some(Governance::new(r, body))).await?;
        let chain = city::order(roles).chain;
        let invitations = if chain.iter().any(|r| r.body.as_ref().is_some_and(|b| b.code.is_some()))
        {
            self.read(city::INVITE_TYPE, |r, body| Invitation::new(&r, body?)).await?
        } else {
            Vec::new()
        };
        Ok(city::terms(self.did, &chain, &invitations))
    }
}

type Body = BTreeMap<String, Value>;

enum Revision {
    Original,
    Edit,
}

struct Details {
    title: String,
    start: Option<i64>,
    end: Option<i64>,
    place: Option<String>,
    tz: Option<String>,
    hidden: bool,
}

impl Details {
    fn read(body: &Body, revision: Revision) -> Option<Self> {
        let text = |key: &str, limit| match body.get(key) {
            Some(Value::Str(value)) if value.encode_utf16().count() <= limit => {
                let value = value.trim();
                Some((!value.is_empty()).then(|| value.to_owned()))
            }
            None => Some(None),
            _ => None,
        };
        let time = |key: &str| match body.get(key) {
            Some(Value::Int(ms)) if (-MAX_DATE_MS..=MAX_DATE_MS).contains(ms) => Some(Some(*ms)),
            None => Some(None),
            _ => None,
        };
        let title = text("title", 80)??;
        let place = text("place", 120)?;
        let tz = text("tz", 64)?;
        let start = time("start")?;
        let end = match time("end") {
            Some(Some(end)) if start.is_some_and(|start| start < end) => Some(end),
            Some(None) => None,
            _ if matches!(revision, Revision::Original) => None,
            _ => return None,
        };
        let cancelled = match body.get("cancelled") {
            Some(Value::Bool(cancelled)) => *cancelled,
            None => false,
            _ => return None,
        };
        let removed = match body.get("state") {
            Some(Value::Str(state)) => match state.as_str() {
                "cancelled" | "removed" => true,
                "live" | "ended" => false,
                _ => return None,
            },
            None => false,
            _ => return None,
        };
        let restricted = match body.get("scope") {
            None => false,
            Some(Value::Str(scope)) => match scope.as_str() {
                "public" => false,
                "polis" | "link" => true,
                _ => return None,
            },
            _ => return None,
        };
        let season = matches!(body.get("kind"), Some(Value::Str(kind)) if kind == "season");
        let hidden = cancelled || removed || season || restricted;
        Some(Self { title, start, end, place, tz, hidden })
    }
}

struct Event {
    path: String,
    at: i64,
    details: Details,
    aliases: BTreeSet<String>,
    hosts: BTreeSet<String>,
    imported_hosts: Vec<String>,
}

impl Event {
    fn read(r: Record, body: Option<&Value>, city: &str) -> Option<(String, Self)> {
        let Value::Map(body) = body? else { return None };
        let details = Details::read(body, Revision::Original)?;
        let mut hosts = BTreeSet::new();
        let mut imported_hosts = Vec::new();
        if body.contains_key("src") {
            if let Some(Value::List(source)) = body.get("srcHosts") {
                for entry in source {
                    if let Value::Map(host) = entry
                        && let Some(Value::Str(id)) = host.get("id")
                        && !id.is_empty()
                    {
                        imported_hosts.push(id.clone());
                    }
                }
            }
        } else if r.path.by != city {
            hosts.insert(r.path.by.clone());
        }
        let key = format!("{}~{}", r.path.by, r.path.key);
        let event = Self {
            path: r.path.to_string(),
            at: r.at,
            details,
            aliases: BTreeSet::new(),
            hosts,
            imported_hosts,
        };
        Some((key, event))
    }

    fn apply(&mut self, change: Change, terms: &[Term]) {
        let hosting = self.hosts.contains(&change.by);
        match change.action {
            Action::Hosts(mut hosts) => {
                if !reviewer(terms, &change.by, i64::MAX) {
                    if !hosting {
                        return;
                    }
                    if hosts.is_empty() {
                        hosts.insert(change.by);
                    }
                }
                self.hosts = hosts;
            }
            Action::Edit { details, title_only } => {
                if change.at > self.at
                    && (hosting || city::held_at(terms, &change.by, Role::Coordinator, change.at))
                {
                    self.at = change.at;
                    if !self.details.hidden && self.details.title != details.title {
                        self.aliases.insert(self.details.title.clone());
                    }
                    if title_only {
                        self.details.title = details.title;
                    } else {
                        self.details = details;
                    }
                }
            }
        }
    }

    fn visible(mut self) -> Option<CityEvent> {
        let Details { title, start, end, place, tz, hidden } = self.details;
        if hidden {
            return None;
        }
        self.aliases.remove(&title);
        let aliases = (!self.aliases.is_empty()).then(|| self.aliases.into_iter().collect());
        Some(CityEvent { path: self.path, title, start, end, place, tz, aliases })
    }
}

fn reviewer(terms: &[Term], by: &str, at: i64) -> bool {
    city::held_at(terms, by, Role::Coordinator, at) || city::held_at(terms, by, Role::Curator, at)
}

enum Action {
    Hosts(BTreeSet<String>),
    Edit { details: Details, title_only: bool },
}

struct Change {
    key: String,
    by: String,
    at: i64,
    cid: Cid,
    action: Action,
}

impl Change {
    fn read(r: Record, body: Option<&Value>) -> Option<Self> {
        let Value::Map(body) = body? else { return None };
        let action = match r.path.ty.as_str() {
            EDIT => Action::Edit {
                details: Details::read(body, Revision::Edit)?,
                title_only: body.len() == 1,
            },
            HOSTS => {
                let Value::List(entries) = body.get("hosts")? else { return None };
                let mut hosts = BTreeSet::new();
                for entry in entries {
                    let Value::Str(name) = entry else { return None };
                    if name.trim().starts_with("did:") {
                        hosts.insert(name.trim().to_owned());
                    }
                }
                Action::Hosts(hosts)
            }
            _ => return None,
        };
        Some(Self { cid: r.cid(), key: r.path.key, by: r.path.by, at: r.at, action })
    }
}

async fn link_hosts(
    source: &Source<'_>,
    events: &mut BTreeMap<String, Event>,
    terms: &[Term],
) -> Result<(), End> {
    let links = source
        .read("sola/account", |r, body| {
            let Value::Map(body) = body? else { return None };
            let (Some(Value::Str(_)), Some(Value::Str(who)), Some(Value::Bool(on))) =
                (body.get("from"), body.get("who"), body.get("on"))
            else {
                return None;
            };
            reviewer(terms, &r.path.by, r.at).then(|| {
                let did = (*on && who.starts_with("did:")).then(|| who.clone());
                (r.path.key.clone(), (r.at, r.cid(), did))
            })
        })
        .await?;
    let mut latest = BTreeMap::new();
    for (id, link) in links {
        if latest.get(&id).is_none_or(|old| old < &link) {
            latest.insert(id, link);
        }
    }
    for event in events.values_mut() {
        for id in &event.imported_hosts {
            if let Some((_, _, Some(did))) = latest.get(id) {
                event.hosts.insert(did.clone());
            }
        }
    }
    Ok(())
}

pub(super) async fn load(http: &Client, origin: &str, did: &str) -> Result<Vec<CityEvent>, End> {
    let source = Source { http, origin, did };
    let (originals, mut changes) = tokio::try_join!(
        source.read(ARCHIVE_TYPES.event, |r, body| Event::read(r, body, did)),
        source.read(EDIT, Change::read),
    )?;
    let mut events: BTreeMap<_, _> = originals.into_iter().collect();
    changes.retain(|c| events.get(&c.key).is_some_and(|e| c.at > e.at));
    if !changes.is_empty() {
        let (terms, lists) = tokio::try_join!(source.terms(), source.read(HOSTS, Change::read))?;
        if changes.iter().filter_map(|c| events.get(&c.key)).any(|e| !e.imported_hosts.is_empty()) {
            link_hosts(&source, &mut events, &terms).await?;
        }
        changes.extend(lists);
        changes.sort_by_key(|c| (c.at, matches!(c.action, Action::Edit { .. }), c.cid));
        for change in changes {
            if let Some(event) = events.get_mut(&change.key) {
                event.apply(change, &terms);
            }
        }
    }
    let mut rows: Vec<_> = events.into_values().filter_map(Event::visible).collect();
    rows.sort_by_key(|event| event.start);
    Ok(rows)
}
