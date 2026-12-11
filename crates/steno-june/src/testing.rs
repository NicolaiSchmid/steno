//! [`FakeJune`]: the Steno sync API in memory, as June's plan describes it
//! (`.plans/2026-12-11-inbox-log-steno-sync.md` in the June repository),
//! behind the same [`Transport`] the Convex client implements. The tests
//! script failures and June-side deletions and read every call.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::StreamExt as _;
use serde_json::{Value, json};
use steno_core::content_hash::sha256;
use tokio::sync::watch;

use crate::transport::{CallError, Results, Transport};

/// June's caps: ids per kind in `ackDeletions`, meetings and profiles in
/// one `changes` answer, the arguments of `putMeeting`.
pub const MAX_IDS: usize = 500;
pub const CHANGES_MEETINGS: usize = 2_000;
pub const CHANGES_PROFILES: usize = 500;
pub const MAX_ARGUMENT_BYTES: usize = 8 * 1024 * 1024;

/// A refusal as the transport reads June's `ConvexError({ code })`.
fn refusal(code: &str) -> CallError {
    CallError::Refused(code.to_owned())
}

/// One call as June saw it.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub path: String,
    pub args: Value,
}

#[derive(Debug, Clone)]
struct Item {
    revision: i64,
    hash: Vec<u8>,
    deleted: bool,
    /// When it was deleted; a profile tombstone revives for a consent
    /// confirmed later.
    deleted_at: Option<chrono::DateTime<chrono::Utc>>,
    body: Value,
}

#[derive(Default)]
struct Inner {
    calls: Vec<Call>,
    meetings: BTreeMap<String, Item>,
    profiles: BTreeMap<String, Item>,
    devices: BTreeSet<String>,
    /// Tombstones each device acknowledged.
    acked: BTreeSet<(String, String)>,
    /// Errors answered before the contract's own, first in first out.
    script: VecDeque<CallError>,
    signed_out: bool,
}

/// Runs before June answers a call, with its path and arguments, outside
/// June's lock.
type Hook = Arc<dyn Fn(&str, &Value) + Send + Sync>;

/// June's sync API in memory.
#[derive(Clone)]
pub struct FakeJune {
    inner: Arc<Mutex<Inner>>,
    version: Arc<watch::Sender<u64>>,
    hook: Arc<Mutex<Option<Hook>>>,
}

impl Default for FakeJune {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeJune {
    #[must_use]
    pub fn new() -> Self {
        FakeJune {
            inner: Arc::new(Mutex::new(Inner::default())),
            version: Arc::new(watch::channel(0).0),
            hook: Arc::new(Mutex::new(None)),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn changed(&self) {
        self.version.send_modify(|version| *version += 1);
    }

    /// Every call so far.
    #[must_use]
    pub fn calls(&self) -> Vec<Call> {
        self.lock().calls.clone()
    }

    /// The calls to `path`.
    #[must_use]
    pub fn calls_to(&self, path: &str) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|call| call.path == path)
            .collect()
    }

    /// Runs `hook` with the path and arguments before every answer: a user acting while
    /// a call is under way.
    pub fn before_answer(&self, hook: impl Fn(&str, &Value) + Send + Sync + 'static) {
        *self.hook.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(hook));
    }

    /// The next calls fail with these errors, one each.
    pub fn fail_next(&self, errors: impl IntoIterator<Item = CallError>) {
        self.lock().script.extend(errors);
    }

    /// Every call answers `Unauthenticated` from now on.
    pub fn sign_out(&self) {
        self.lock().signed_out = true;
    }

    /// The meeting June holds, if any and not deleted.
    #[must_use]
    pub fn meeting(&self, id: &str) -> Option<(i64, Value)> {
        self.lock()
            .meetings
            .get(id)
            .filter(|item| !item.deleted)
            .map(|item| (item.revision, item.body.clone()))
    }

    #[must_use]
    pub fn is_tombstone(&self, id: &str) -> bool {
        self.lock()
            .meetings
            .get(id)
            .is_some_and(|item| item.deleted)
    }

    /// The profile June holds, if any and not deleted.
    #[must_use]
    pub fn profile(&self, id: &str) -> Option<Value> {
        self.lock()
            .profiles
            .get(id)
            .filter(|item| !item.deleted)
            .map(|item| item.body.clone())
    }

    /// The user deleted the meeting in June's dashboard.
    pub fn delete_meeting_in_june(&self, id: &str) {
        if let Some(item) = self.lock().meetings.get_mut(id) {
            item.deleted = true;
            item.deleted_at = Some(chrono::Utc::now());
            item.revision += 1;
            item.body = Value::Null;
        }
        self.changed();
    }

    /// The user deleted the voice profile in June's settings.
    pub fn delete_profile_in_june(&self, id: &str) {
        if let Some(item) = self.lock().profiles.get_mut(id) {
            item.deleted = true;
            item.deleted_at = Some(chrono::Utc::now());
            item.revision += 1;
            item.body = Value::Null;
        }
        self.changed();
    }

    /// A profile another device sent.
    pub fn add_profile(&self, profile: Value) {
        let id = profile["personId"].as_str().unwrap_or_default().to_owned();
        {
            let mut inner = self.lock();
            let revision = inner.profiles.get(&id).map_or(1, |item| item.revision + 1);
            inner.profiles.insert(
                id,
                Item {
                    revision,
                    hash: Vec::new(),
                    deleted: false,
                    deleted_at: None,
                    body: profile,
                },
            );
        }
        self.changed();
    }

    /// Whether `device` acknowledged the tombstone of `id`.
    #[must_use]
    pub fn acknowledged(&self, device: &str, id: &str) -> bool {
        self.lock()
            .acked
            .contains(&(device.to_owned(), id.to_owned()))
    }

    fn changes(inner: &Inner, device: &str) -> Value {
        let list = |items: &BTreeMap<String, Item>, key: &str, cap: usize| -> Vec<Value> {
            items
                .iter()
                .filter(|(id, item)| {
                    !item.deleted || !inner.acked.contains(&(device.to_owned(), (*id).clone()))
                })
                .map(|(id, item)| {
                    json!({
                        key: id,
                        "revision": item.revision,
                        "state": if item.deleted { "deleted" } else { "present" },
                        "updatedAt": 0,
                    })
                })
                .take(cap)
                .collect()
        };
        json!({
            "meetings": list(&inner.meetings, "meetingId", CHANGES_MEETINGS),
            "profiles": list(&inner.profiles, "personId", CHANGES_PROFILES),
        })
    }

    #[allow(clippy::too_many_lines)] // One arm per function, as the contract lists them.
    fn answer(&self, path: &str, args: &Value) -> Result<Value, CallError> {
        let hook = self
            .hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(hook) = hook {
            hook(path, args);
        }
        let mut inner = self.lock();
        inner.calls.push(Call {
            path: path.to_owned(),
            args: args.clone(),
        });
        if let Some(error) = inner.script.pop_front() {
            return Err(error);
        }
        if inner.signed_out {
            return Err(CallError::Unauthenticated);
        }
        let text = |key: &str| args[key].as_str().unwrap_or_default().to_owned();
        let device = text("deviceId");
        match path {
            "steno/sync:whoami" => {
                Ok(json!({"userId": "user_1", "email": "ada@example.com", "name": "Ada"}))
            }
            "steno/sync:registerDevice" => {
                inner.devices.insert(device.clone());
                Ok(json!({"deviceId": device}))
            }
            "steno/sync:putMeeting" => {
                if args.to_string().len() > MAX_ARGUMENT_BYTES {
                    return Err(refusal("too_large"));
                }
                let meeting = args["meeting"].clone();
                let id = meeting["meeting"]["id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let hash = sha256(meeting.to_string().as_bytes());
                let answer = match inner.meetings.get_mut(&id) {
                    Some(item) if item.deleted => {
                        json!({"status": "deleted", "revision": item.revision})
                    }
                    Some(item) if item.hash == hash => {
                        json!({"status": "unchanged", "revision": item.revision})
                    }
                    Some(item) => {
                        item.revision += 1;
                        item.hash = hash;
                        item.body = meeting;
                        json!({"status": "revised", "revision": item.revision})
                    }
                    None => {
                        inner.meetings.insert(
                            id,
                            Item {
                                revision: 1,
                                hash,
                                deleted: false,
                                deleted_at: None,
                                body: meeting,
                            },
                        );
                        json!({"status": "created", "revision": 1})
                    }
                };
                Ok(answer)
            }
            "steno/sync:deleteMeeting" => {
                let id = text("meetingId");
                Ok(match inner.meetings.get_mut(&id) {
                    Some(item) => {
                        if !item.deleted {
                            item.deleted = true;
                            item.deleted_at = Some(chrono::Utc::now());
                            item.revision += 1;
                            item.body = Value::Null;
                        }
                        // The device that deleted it needs no tombstone.
                        inner.acked.insert((device, id));
                        json!({"status": "deleted"})
                    }
                    None => json!({"status": "unknown"}),
                })
            }
            "steno/sync:changes" => Ok(Self::changes(&inner, &device)),
            "steno/sync:ackDeletions" => {
                for key in ["meetingIds", "personIds"] {
                    if args[key].as_array().is_some_and(|ids| ids.len() > MAX_IDS) {
                        return Err(refusal("too_many_ids"));
                    }
                }
                for key in ["meetingIds", "personIds"] {
                    for id in args[key].as_array().into_iter().flatten() {
                        let id = id.as_str().unwrap_or_default().to_owned();
                        inner.acked.insert((device.clone(), id));
                    }
                }
                Ok(json!({}))
            }
            "steno/sync:getProfile" => Ok(inner
                .profiles
                .get(&text("personId"))
                .filter(|item| !item.deleted)
                .map_or(Value::Null, |item| item.body.clone())),
            "steno/sync:putProfile" => {
                let profile = args["profile"].clone();
                if profile.get("consent").is_none_or(Value::is_null) {
                    return Err(refusal("consent_required"));
                }
                let id = profile["personId"].as_str().unwrap_or_default().to_owned();
                let hash = sha256(profile.to_string().as_bytes());
                let confirmed_at = profile["consent"]["confirmedAt"]
                    .as_str()
                    .and_then(steno_core::json::parse_date);
                Ok(match inner.profiles.get_mut(&id) {
                    // A consent confirmed after the deletion revives it.
                    Some(item)
                        if item.deleted
                            && confirmed_at
                                .zip(item.deleted_at)
                                .is_some_and(|(confirmed, deleted)| confirmed > deleted) =>
                    {
                        item.deleted = false;
                        item.deleted_at = None;
                        item.revision += 1;
                        item.hash = hash;
                        item.body = profile;
                        json!({"status": "revised", "revision": item.revision})
                    }
                    Some(item) if item.deleted => {
                        json!({"status": "deleted", "revision": item.revision})
                    }
                    Some(item) if item.hash == hash => {
                        json!({"status": "unchanged", "revision": item.revision})
                    }
                    Some(item) => {
                        item.revision += 1;
                        item.hash = hash;
                        item.body = profile;
                        json!({"status": "revised", "revision": item.revision})
                    }
                    None => {
                        inner.profiles.insert(
                            id,
                            Item {
                                revision: 1,
                                hash,
                                deleted: false,
                                deleted_at: None,
                                body: profile,
                            },
                        );
                        json!({"status": "created", "revision": 1})
                    }
                })
            }
            "steno/sync:deleteProfile" => {
                let id = text("personId");
                Ok(match inner.profiles.get_mut(&id) {
                    Some(item) => {
                        item.deleted = true;
                        item.deleted_at = Some(chrono::Utc::now());
                        item.revision += 1;
                        item.body = Value::Null;
                        inner.acked.insert((device, id));
                        json!({"status": "deleted"})
                    }
                    None => json!({"status": "unknown"}),
                })
            }
            other => Err(CallError::Refused(format!("no function {other}"))),
        }
    }
}

#[async_trait::async_trait]
impl Transport for FakeJune {
    async fn query(&self, path: &str, args: Value) -> Result<Value, CallError> {
        self.answer(path, &args)
    }

    async fn mutation(&self, path: &str, args: Value) -> Result<Value, CallError> {
        let answer = self.answer(path, &args);
        if answer.is_ok() {
            self.changed();
        }
        answer
    }

    async fn subscribe(&self, path: &str, args: Value) -> Result<Results, CallError> {
        let receiver = self.version.subscribe();
        let june = self.clone();
        let path = path.to_owned();
        // The current result at once, then one per change.
        let first = futures_util::stream::once({
            let (june, path, args) = (june.clone(), path.clone(), args.clone());
            async move { june.answer(&path, &args) }
        });
        let rest = tokio_stream_from_watch(receiver).map(move |()| june.answer(&path, &args));
        Ok(Box::pin(first.chain(rest)))
    }
}

/// A stream with one item per change of `receiver`.
fn tokio_stream_from_watch(
    receiver: watch::Receiver<u64>,
) -> impl futures_util::Stream<Item = ()> + Send {
    futures_util::stream::unfold(receiver, |mut receiver| async move {
        receiver.changed().await.ok()?;
        Some(((), receiver))
    })
}
