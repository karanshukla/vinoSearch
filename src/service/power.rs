//! Holding indexing for power: on battery while `index_on_battery` is
//! false, while power-profiles-daemon (or tuned-ppd, which serves the
//! same interface) has the power-saver profile on, and while the system
//! suspends.
//!
//! The profile is watched on the system bus, by its PropertiesChanged signal
//! and by the name's owner coming and going, so nothing is polled and a
//! daemon started or restarted later is picked up. Without one on the bus,
//! or without a system bus at all, power saver never holds anything. The
//! battery is read from sysfs every BATTERY_EVERY, as `sched::Pace` does.
//!
//! Held work waits in the worker with what a PauseIndexing holds, and a
//! `Job::Retry` runs it once nothing holds it any more. Audio and video wait
//! for a charger whatever `index_on_battery` says, so plugging one in
//! sends a Retry too.
//!
//! An NPU request in flight across a suspend can hang for good on resume
//! (vinoWhisper#256), so a logind delay lock holds the suspend until the
//! file being indexed stops at its next chunk, or SLEEP_WAIT runs out.

use crate::service::sched;
use crate::service::worker::{Job, Status};
use futures_lite::StreamExt;
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use vinosearch_shared::dbus::hold;
use zbus::OwnedVariant;

const PPD: &str = "net.hadess.PowerProfiles";
const PPD_PATH: &str = "/net/hadess/PowerProfiles";
const PROFILE: &str = "ActiveProfile";
const POWER_SAVER: &str = "power-saver";
const BATTERY_EVERY: Duration = Duration::from_secs(10);
const LOGIND: &str = "org.freedesktop.login1";
const LOGIND_PATH: &str = "/org/freedesktop/login1";
const LOGIND_MANAGER: &str = "org.freedesktop.login1.Manager";
/// Under logind's InhibitDelayMaxSec, 5 s by default.
const SLEEP_WAIT: Duration = Duration::from_secs(4);

/// Why indexing is held for power.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    /// On battery, and `index_on_battery = false`.
    Charger,
    /// The power-saver profile is on.
    PowerSaver,
    /// The system is suspending.
    Sleep,
}

impl Hold {
    /// The value of `power_hold` in Control1's Status.
    pub fn key(self) -> &'static str {
        match self {
            Hold::Charger => hold::CHARGER,
            Hold::PowerSaver => hold::POWER_SAVER,
            Hold::Sleep => hold::SLEEP,
        }
    }

    fn says(self) -> &'static str {
        match self {
            Hold::Charger => "waiting for a charger",
            Hold::PowerSaver => "power saver is on",
            Hold::Sleep => "suspending",
        }
    }
}

/// Whether indexing waits, and why. Waiting for a charger comes first: it
/// outlasts power saver, which a charger usually turns off. A suspend
/// holds whatever else does (pinned by `tests::what_holds_indexing`).
pub fn hold(
    index_on_battery: bool,
    on_battery: bool,
    power_saver: bool,
    sleeping: bool,
) -> Option<Hold> {
    if sleeping {
        Some(Hold::Sleep)
    } else if on_battery && !index_on_battery {
        Some(Hold::Charger)
    } else if power_saver {
        Some(Hold::PowerSaver)
    } else {
        None
    }
}

/// What the hold is decided from, kept in `Status`.
#[derive(Default)]
pub struct State {
    /// `index_on_battery = false`, so false is the default.
    charger_only: AtomicBool,
    on_battery: AtomicBool,
    power_saver: AtomicBool,
    sleeping: AtomicBool,
    /// Taken by `update`, so two changes at once can't both miss a release.
    lock: Mutex<()>,
}

impl State {
    pub fn hold(&self) -> Option<Hold> {
        hold(
            !self.charger_only.load(Ordering::Relaxed),
            self.on_battery.load(Ordering::Relaxed),
            self.power_saver.load(Ordering::Relaxed),
            self.sleeping.load(Ordering::Relaxed),
        )
    }

    /// Apply `change`; true when that released held indexing, or with
    /// nothing held brought a charger, which media waits for: either needs
    /// a Retry (pinned by `tests::only_the_last_release_asks_for_a_retry`
    /// and `tests::a_charger_asks_for_a_retry_even_when_nothing_was_held`).
    fn update(&self, change: impl FnOnce(&Self)) -> bool {
        let _guard = self.lock.lock().unwrap();
        let before = self.hold();
        let was_on_battery = self.on_battery();
        change(self);
        let after = self.hold();
        let plugged_in = was_on_battery && !self.on_battery();
        if before != after {
            match after {
                Some(h) => eprintln!("indexing held: {}", h.says()),
                None => eprintln!("indexing resumed"),
            }
        }
        (before.is_some() || plugged_in) && after.is_none()
    }

    /// On battery now, whatever `index_on_battery` says: media waits for AC
    /// either way.
    pub fn on_battery(&self) -> bool {
        self.on_battery.load(Ordering::Relaxed)
    }

    pub fn set_index_on_battery(&self, on: bool) -> bool {
        self.update(|s| s.charger_only.store(!on, Ordering::Relaxed))
    }

    pub fn set_on_battery(&self, on: bool) -> bool {
        self.update(|s| s.on_battery.store(on, Ordering::Relaxed))
    }

    pub fn set_power_saver(&self, on: bool) -> bool {
        self.update(|s| s.power_saver.store(on, Ordering::Relaxed))
    }

    pub fn set_sleeping(&self, on: bool) -> bool {
        self.update(|s| s.sleeping.store(on, Ordering::Relaxed))
    }
}

/// Watch the battery and the power profile for as long as the process runs,
/// sending `Job::Retry` to `jobs` when indexing may go on again. The battery
/// is read once before returning, so a job started before the first poll is
/// held already.
pub fn spawn(jobs: mpsc::Sender<Job>, status: Arc<Status>) {
    status.power.set_on_battery(sched::on_battery());
    let (battery_jobs, battery_status) = (jobs.clone(), status.clone());
    std::thread::spawn(move || poll_battery(&battery_jobs, &battery_status));
    let (sleep_jobs, sleep_status) = (jobs.clone(), status.clone());
    std::thread::spawn(move || {
        if let Err(e) = watch_sleep(&sleep_jobs, &sleep_status) {
            eprintln!("suspend not watched: {e}");
        }
    });
    std::thread::spawn(move || {
        if let Err(e) = watch_profile(&jobs, &status) {
            eprintln!("power profile not watched: {e}");
        }
    });
}

/// Until the worker hangs up.
fn poll_battery(jobs: &mpsc::Sender<Job>, status: &Status) {
    loop {
        std::thread::sleep(BATTERY_EVERY);
        if status.power.set_on_battery(sched::on_battery()) && jobs.send(Job::Retry).is_err() {
            return;
        }
    }
}

fn set_power_saver(jobs: &mpsc::Sender<Job>, status: &Status, on: bool) {
    if status.power.set_power_saver(on) {
        let _ = jobs.send(Job::Retry);
    }
}

/// The active profile is power saver; false when it can't be read (no
/// daemon on the bus).
async fn read_profile(conn: &zbus::Connection) -> bool {
    let reply = conn
        .call_method(
            Some(PPD),
            PPD_PATH,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(PPD, PROFILE),
        )
        .await;
    reply
        .and_then(|reply| reply.body().deserialize::<OwnedVariant>())
        .ok()
        .and_then(|v| String::try_from(v).ok())
        .is_some_and(|p| p == POWER_SAVER)
}

/// What a PropertiesChanged body says about the profile.
#[derive(Debug, PartialEq)]
enum Change {
    /// The signal is about something else.
    Unrelated,
    /// The profile, from the signal: power saver or not.
    Now(bool),
    /// The profile was invalidated: read it again.
    Reread,
}

fn changed_profile(
    interface: &str,
    changed: &HashMap<String, OwnedVariant>,
    invalidated: &[String],
) -> Change {
    if interface != PPD {
        return Change::Unrelated;
    }
    if let Some(v) = changed.get(PROFILE) {
        return Change::Now(
            v.try_clone()
                .ok()
                .and_then(|v| String::try_from(v).ok())
                .is_some_and(|p| p == POWER_SAVER),
        );
    }
    if invalidated.iter().any(|p| p == PROFILE) {
        Change::Reread
    } else {
        Change::Unrelated
    }
}

/// Signals on `conn` matching `rule`.
async fn signals(
    conn: &zbus::Connection,
    rule: zbus::Result<zbus::MatchRule<'static>>,
) -> zbus::Result<zbus::MessageStream> {
    zbus::MessageStream::for_match_rule(rule?, conn, NonZeroUsize::new(8)).await
}

/// The daemon starting, stopping or restarting.
fn owner_changed() -> zbus::Result<zbus::MatchRule<'static>> {
    zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.DBus")
        .interface("org.freedesktop.DBus")
        .member("NameOwnerChanged")
        .add_arg(PPD)
        .build()
}

fn profile_changed() -> zbus::Result<zbus::MatchRule<'static>> {
    zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(PPD)
        .path(PPD_PATH)
        .interface("org.freedesktop.DBus.Properties")
        .member("PropertiesChanged")
        .add_arg(PPD)
        .build()
}

/// Both streams are subscribed before the first read, so a change between
/// the two isn't missed.
fn watch_profile(jobs: &mpsc::Sender<Job>, status: &Arc<Status>) -> zbus::Result<()> {
    zbus::block_on(async {
        let conn = zbus::Connection::system().await?;
        let owner = signals(&conn, owner_changed()).await?;
        let mut changes = signals(&conn, profile_changed()).await?;
        set_power_saver(jobs, status, read_profile(&conn).await);
        let (owner_jobs, owner_status) = (jobs.clone(), status.clone());
        std::thread::spawn(move || follow_owner(owner, &owner_jobs, &owner_status));
        while let Some(msg) = changes.next().await {
            type Body = (String, HashMap<String, OwnedVariant>, Vec<String>);
            let Ok(msg) = msg else { continue };
            let Ok((interface, changed, invalidated)) = msg.body().deserialize::<Body>() else {
                continue;
            };
            let on = match changed_profile(&interface, &changed, &invalidated) {
                Change::Unrelated => continue,
                Change::Now(on) => on,
                Change::Reread => read_profile(&conn).await,
            };
            set_power_saver(jobs, status, on);
        }
        Ok(())
    })
}

/// Follow the daemon's owner on a thread and connection of its own: a
/// connection is only driven by the thread that blocks on it. With the
/// daemon gone there is no power saver; a new owner is asked what it says.
fn follow_owner(mut owner: zbus::MessageStream, jobs: &mpsc::Sender<Job>, status: &Status) {
    zbus::block_on(async move {
        let Ok(conn) = zbus::Connection::system().await else {
            return;
        };
        while let Some(msg) = owner.next().await {
            let Ok(msg) = msg else { continue };
            let Ok((_, _, new)) = msg.body().deserialize::<(String, String, String)>() else {
                continue;
            };
            let on = !new.is_empty() && read_profile(&conn).await;
            set_power_saver(jobs, status, on);
        }
    })
}

fn prepare_for_sleep() -> zbus::Result<zbus::MatchRule<'static>> {
    zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(LOGIND)
        .path(LOGIND_PATH)
        .interface(LOGIND_MANAGER)
        .member("PrepareForSleep")
        .build()
}

/// A delay lock on sleep: logind waits for it to close, up to
/// InhibitDelayMaxSec. None, logged, when logind refuses one.
async fn delay_sleep(conn: &zbus::Connection) -> Option<zbus::OwnedFd> {
    let reply = conn
        .call_method(
            Some(LOGIND),
            LOGIND_PATH,
            Some(LOGIND_MANAGER),
            "Inhibit",
            &(
                "sleep",
                "vinoSearch",
                "Stopping indexing before the NPU suspends",
                "delay",
            ),
        )
        .await;
    match reply.and_then(|r| r.body().deserialize::<zbus::OwnedFd>()) {
        Ok(fd) => Some(fd),
        Err(e) => {
            eprintln!("no delay lock on suspend: {e}");
            None
        }
    }
}

/// Wait up to `limit` for `busy` to turn false.
fn wait_while(busy: impl Fn() -> bool, limit: Duration) -> bool {
    let until = std::time::Instant::now() + limit;
    while busy() {
        if std::time::Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

/// Hold indexing from logind's PrepareForSleep(true) to PrepareForSleep(false),
/// keeping the suspend waiting until the worker is out of its file. The lock
/// is taken again after each resume.
fn watch_sleep(jobs: &mpsc::Sender<Job>, status: &Status) -> zbus::Result<()> {
    zbus::block_on(async {
        let conn = zbus::Connection::system().await?;
        let mut sleeps = signals(&conn, prepare_for_sleep()).await?;
        let mut lock = delay_sleep(&conn).await;
        while let Some(msg) = sleeps.next().await {
            let Ok(msg) = msg else { continue };
            let Ok(going) = msg.body().deserialize::<bool>() else {
                continue;
            };
            if going {
                status.power.set_sleeping(true);
                let busy = || status.working.load(Ordering::Relaxed);
                if !wait_while(busy, SLEEP_WAIT) {
                    eprintln!("suspending with indexing still in a chunk");
                }
                drop(lock.take());
            } else {
                if status.power.set_sleeping(false) {
                    let _ = jobs.send(Job::Retry);
                }
                if lock.is_none() {
                    lock = delay_sleep(&conn).await;
                }
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::Variant;

    #[test]
    fn what_holds_indexing() {
        assert_eq!(hold(true, false, false, false), None);
        assert_eq!(hold(true, true, false, false), None);
        assert_eq!(hold(false, false, false, false), None);
        assert_eq!(hold(false, true, false, false), Some(Hold::Charger));
        assert_eq!(hold(true, false, true, false), Some(Hold::PowerSaver));
        assert_eq!(hold(true, true, true, false), Some(Hold::PowerSaver));
        assert_eq!(hold(false, true, true, false), Some(Hold::Charger));
        assert_eq!(hold(false, false, true, false), Some(Hold::PowerSaver));
        assert_eq!(hold(true, false, false, true), Some(Hold::Sleep));
        assert_eq!(hold(false, true, true, true), Some(Hold::Sleep));
    }

    #[test]
    fn waking_from_sleep_asks_for_a_retry() {
        let s = State::default();
        assert!(!s.set_sleeping(true));
        assert_eq!(s.hold(), Some(Hold::Sleep));
        assert!(s.set_sleeping(false));
        assert_eq!(s.hold(), None);
        assert!(!s.set_power_saver(true));
        assert!(!s.set_sleeping(true));
        assert!(
            !s.set_sleeping(false),
            "power saver still holds it after the resume"
        );
    }

    #[test]
    fn waiting_out_the_worker_stops_at_the_limit() {
        assert!(wait_while(|| false, Duration::ZERO));
        assert!(!wait_while(|| true, Duration::from_millis(60)));
    }

    #[test]
    fn only_the_last_release_asks_for_a_retry() {
        let s = State::default();
        assert_eq!(s.hold(), None);
        assert!(!s.set_on_battery(true));
        assert_eq!(s.hold(), None, "index_on_battery defaults to true");
        assert!(!s.set_index_on_battery(false));
        assert_eq!(s.hold(), Some(Hold::Charger));
        assert!(!s.set_power_saver(true));
        assert!(
            !s.set_on_battery(false),
            "plugged in: power saver still holds it"
        );
        assert_eq!(s.hold(), Some(Hold::PowerSaver));
        assert!(s.set_power_saver(false));
        assert_eq!(s.hold(), None);
        assert!(
            !s.set_power_saver(false),
            "setting what is already so releases nothing"
        );
        assert!(!s.set_on_battery(true));
        assert!(
            s.set_index_on_battery(true),
            "unplugged again, then the setting turned back on"
        );
    }

    #[test]
    fn a_charger_asks_for_a_retry_even_when_nothing_was_held() {
        let s = State::default();
        assert!(!s.set_on_battery(true));
        assert_eq!(s.hold(), None, "index_on_battery is on by default");
        assert!(s.set_on_battery(false), "media waits for the charger");
        assert!(
            !s.set_on_battery(false),
            "still plugged in: nothing new to run"
        );
        assert!(!s.set_on_battery(true), "unplugging: nothing new to run");
        assert!(!s.set_power_saver(true));
        assert!(
            !s.set_on_battery(false),
            "a charger under power saver runs nothing yet"
        );
        assert!(
            s.set_power_saver(false),
            "the Retry comes when power saver ends"
        );
    }

    fn profile(p: &str) -> HashMap<String, OwnedVariant> {
        HashMap::from([(
            PROFILE.to_owned(),
            OwnedVariant::try_from(Variant::from(p)).unwrap(),
        )])
    }

    #[test]
    fn reads_the_profile_from_properties_changed() {
        assert_eq!(
            changed_profile(PPD, &profile("power-saver"), &[]),
            Change::Now(true)
        );
        assert_eq!(
            changed_profile(PPD, &profile("balanced"), &[]),
            Change::Now(false)
        );
        assert_eq!(
            changed_profile(PPD, &profile("performance"), &[]),
            Change::Now(false)
        );
    }

    #[test]
    fn another_property_or_interface_is_unrelated() {
        let other = HashMap::from([(
            "PerformanceDegraded".to_owned(),
            OwnedVariant::try_from(Variant::from("")).unwrap(),
        )]);
        assert_eq!(changed_profile(PPD, &other, &[]), Change::Unrelated);
        assert_eq!(
            changed_profile("org.example", &profile("power-saver"), &[]),
            Change::Unrelated
        );
    }

    #[test]
    fn an_invalidated_profile_is_read_again() {
        assert_eq!(
            changed_profile(PPD, &HashMap::new(), &[PROFILE.to_owned()]),
            Change::Reread
        );
    }
}
