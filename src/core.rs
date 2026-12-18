//! The background worker that owns the torrent engine.
//!
//! The UI never touches the engine directly: it sends [`Cmd`]s and reads the
//! latest [`Snapshot`]. Everything that must keep running while the window is
//! hidden (kill switch, turtle schedule, seeding rules, RSS, watch folder)
//! lives here.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{Datelike, Local, NaiveTime};
use serde::{Deserialize, Serialize};

use crate::applog;
use crate::engine::ffi::{self, AddOptions, Engine, FileEntry, LtSettings, TorrentInfo};
use crate::rss::{FeedItem, RssHistory};
use crate::settings::{SeedAction, Settings};

pub enum Cmd {
    ApplySettings(Box<Settings>),
    /// `save_path` is the folder the user picked; None = category/default folder.
    AddMagnet { uri: String, category: String, choice: AddChoice, save_path: Option<String> },
    AddTorrent { data: Vec<u8>, category: String, choice: AddChoice, priorities: Option<Vec<u8>>, save_path: Option<String> },
    AddFromUrl { url: String, category: String },
    /// From the remote-control API: replies with the torrent's v1 hash (what
    /// Sonarr-style apps use as its ID) and whether it was already in the list.
    RemoteAdd { magnet: Option<String>, data: Option<Vec<u8>>, category: String, save_path: Option<String>, paused: bool, reply: Sender<Result<(String, bool), String>> },
    SetCategory { hash: String, category: String },
    Pause(String),
    Resume(String),
    /// Start a queued torrent now, past the active-torrent limit.
    ForceStart(String),
    /// `by_user`: from the Lifestream page or window (not Midgar/Turks). A
    /// finished download removed by the user with its files kept is handed
    /// off instead (see `HANDOFF_SECS`).
    Remove { hash: String, delete_files: bool, by_user: bool },
    Recheck(String),
    Sequential(String, bool),
    SuperSeed(String, bool),
    FirstLast(String),
    QueueTop(String),
    /// Move a torrent to this download-queue position (0 = top).
    QueueSet(String, i32),
    /// Move a torrent's files to another folder.
    Move { hash: String, path: String },
    FilePriority { hash: String, index: i32, priority: i32 },
    AddTracker(String, String),
    WatchFiles(Option<String>),
    PauseAll,
    /// Take every torrent off the list: finished ones are handed off to
    /// Midgar/Turks, unfinished ones keep their files.
    RemoveAllKeepFiles,
    ResumeAll,
    SetTurtle(bool),
    #[cfg_attr(not(windows), allow(dead_code))]
    SetRss(bool),
    CopyMagnet(String),
    /// Copy several magnet links, one per line.
    CopyMagnets(Vec<String>),
    RssCheckNow,
    UpdateBlocklist,
    LeakCheck,
    SaveNow,
    Shutdown,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct AddChoice {
    pub paused: bool,
    pub sequential: bool,
    pub first_last: bool,
    pub skip_check: bool,
}

#[derive(Clone, Debug, Default)]
pub struct TorrentView {
    pub info: TorrentInfo,
    pub category: String,
    pub ratio: f64,
    pub eta_secs: Option<i64>,
    pub seed_goal_met: bool,
    /// Stopped with the Stop button (shown as STOPPED rather than PAUSED).
    pub stopped: bool,
    /// How long it has been trying to download without getting any data, in
    /// seconds. Only counts while it is actually downloading and the network
    /// works, so a queued, paused or VPN-held torrent stays at 0. Midgar and
    /// Turks use it to give up on a dead release and pick another.
    pub stalled_secs: i64,
    /// Removed from the list by the user when finished: hidden, paused, and
    /// reported as done seeding so Midgar/Turks file it and then delete it.
    pub handoff: bool,
}

/// How long a handed-off download waits for Midgar or Turks to file and
/// delete it. After that nobody is going to (say it was added by hand), so it
/// leaves the list with its files kept, as a removal did before.
pub const HANDOFF_SECS: u64 = 24 * 3600;

/// `LIFESTREAM_HANDOFF_SECS` shortens the wait, for testing only.
fn handoff_secs() -> u64 {
    std::env::var("LIFESTREAM_HANDOFF_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(HANDOFF_SECS)
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// A finished download that sat in the main download folder for `hours`
/// without Midgar or Turks taking it (they take it by removing it).
pub fn unclaimed_due(i: &TorrentInfo, handoff: bool, hours: f32, download_dir: &str, now_unix: i64) -> bool {
    if hours <= 0.0 || handoff || i.moving || !is_complete(i) || i.completed_time <= 0 {
        return false;
    }
    let same = |a: &str, b: &str| a.trim_end_matches('/') == b.trim_end_matches('/');
    same(&i.save_path, download_dir) && now_unix - i.completed_time > (hours * 3600.0) as i64
}

/// Every wanted byte is there.
pub fn is_complete(i: &TorrentInfo) -> bool {
    i.has_metadata && i.total_wanted > 0 && i.total_done >= i.total_wanted
}

/// Where traffic comes out on the internet, as seen by ipinfo.io.
#[derive(Clone, Debug)]
pub struct IpInfo {
    pub ip: String,
    pub org: String,
    pub place: String,
}

#[derive(Clone, Debug)]
pub struct LeakResult {
    /// Your normal connection (what browsers and other apps use).
    pub normal: Result<IpInfo, String>,
    /// Sent from the adapter torrents are bound to, exactly like libtorrent does.
    pub torrent: Option<Result<IpInfo, String>>,
    pub bound_ip: Option<String>,
}

fn lookup_ip(local: Option<std::net::IpAddr>) -> Result<IpInfo, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .local_address(local)
        .no_proxy()
        .user_agent("Lifestream")
        .build()
        .map_err(|e| e.to_string())?;
    match client
        .get(std::env::var("LIFESTREAM_IPINFO_URL").unwrap_or_else(|_| "https://ipinfo.io/json".into()))
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.json::<serde_json::Value>())
    {
        Ok(j) => {
            let t = |k: &str| j.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
            // "AS9009 M247 Europe SRL" -> "M247 Europe SRL"
            let org = t("org");
            let org = match org.split_once(' ') {
                Some((asn, rest)) if asn.starts_with("AS") => rest.to_string(),
                _ => org,
            };
            let place = [t("city"), t("region"), t("country")]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            Ok(IpInfo { ip: t("ip"), org, place })
        }
        Err(first) => client
            .get("https://api.ipify.org")
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.text())
            .map(|ip| IpInfo { ip: ip.trim().to_string(), org: String::new(), place: String::new() })
            .map_err(|_| format!("no response ({first})")),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrgKind {
    Vpn,
    HomeIsp,
    Unknown,
}

/// Rough guess from the provider name whether an exit address is a VPN or
/// datacenter (good) or a home internet provider (bad).
/// What the kill switch should do, given the chosen adapter's state.
#[derive(Debug, PartialEq)]
pub struct KillDecision {
    pub hold: bool,
    pub reason: String,
    /// The address to bind to, if any.
    pub ip: Option<String>,
}

/// `found` is None when the adapter isn't there, else its (IPv4, IPv6).
pub fn kill_decision(adapter: &str, found: Option<(Option<String>, Option<String>)>, kill_switch: bool, no_ipv6: bool) -> KillDecision {
    let mut d = KillDecision { hold: false, reason: String::new(), ip: None };
    if adapter.is_empty() {
        if kill_switch {
            d.hold = true;
            let place = if cfg!(feature = "gui") { "on the Connection page" } else { "in Settings" };
            d.reason = format!("Pick your VPN adapter {place}. Downloads wait until you do, because the kill switch is on.");
        }
        return d;
    }
    match found {
        Some((v4, v6)) => {
            d.ip = v4.or(if no_ipv6 { None } else { v6 });
            if d.ip.is_none() && kill_switch {
                d.hold = true;
                d.reason = format!("{adapter} has no usable address. Everything is paused until it does.");
            }
        }
        None => {
            if kill_switch {
                d.hold = true;
                d.reason = format!("{adapter} is down. Everything is paused until it comes back.");
            }
        }
    }
    d
}

/// Is `now` (weekday 0 = Monday, time of day) inside the turtle schedule?
/// Overnight windows (22:00 to 06:00) belong to the day they start.
pub fn in_window(from: &str, to: &str, days: &[bool; 7], weekday: usize, now: NaiveTime) -> bool {
    let parse = |t: &str| NaiveTime::parse_from_str(t.trim(), "%H:%M").ok();
    let (Some(from), Some(to)) = (parse(from), parse(to)) else {
        return false;
    };
    if from <= to {
        days[weekday] && now >= from && now < to
    } else {
        let yesterday = (weekday + 6) % 7;
        (days[weekday] && now >= from) || (days[yesterday] && now < to)
    }
}

/// Has a finished torrent reached its stop-seeding goal?
pub fn goal_met(state: i32, is_private: bool, seeding_secs: i64, ratio: f64, s: &Settings) -> bool {
    if state != 4 && state != 3 {
        return false;
    }
    if is_private && s.private_honor_seed && (seeding_secs as f32) < s.private_min_seed_hours * 3600.0 {
        return false;
    }
    (s.ratio_limit > 0.0 && ratio >= s.ratio_limit as f64) || (s.seed_hours > 0.0 && seeding_secs as f32 >= s.seed_hours * 3600.0)
}

pub fn org_kind(org: &str) -> OrgKind {
    let o = org.to_lowercase();
    const ISP: &[&str] = &[
        "charter", "spectrum", "comcast", "xfinity", "at&t", "att services", "verizon", "cox comm",
        "frontier", "centurylink", "lumen", "windstream", "optimum", "altice", "cablevision", "mediacom",
        "t-mobile", "tmobile", "rcn", "wideopenwest", "google fiber", "sparklight", "cable one",
        "breezeline", "ziply", "brightspeed", "consolidated comm", "metronet", "astound", "suddenlink",
        "rogers", "bell canada", "shaw comm", "telus", "videotron", "virgin media", "british telecom",
        "sky uk", "deutsche telekom", "vodafone", "orange", "starlink", "spacex", "viasat", "hughes",
    ];
    const VPN: &[&str] = &[
        "m247", "datacamp", "cdn77", "proton", "mullvad", "31173", "tefincom", "nord", "packethub",
        "clouvider", "leaseweb", "ovh", "digitalocean", "hetzner", "choopa", "vultr", "linode", "akamai",
        "amazon", "google cloud", "microsoft", "zenlayer", "hostroyale", "xtom", "performive",
        "gsl networks", "tzulo", "quadranet", "psychz", "hivelocity", "colocrossing", "private internet",
        "kape", "expressvpn", "surfshark", "windscribe", "ivpn", "airvpn", "i3d", "worldstream", "estnoc",
        "host universal", "creanova", "fdcservers", "100tb", "ipxo", "contabo", "datapacket", "hydra",
        "cloudflare", "oracle", "g-core", "gcore", "stark industries", "aeza", "servers.com", "redstation",
        "vpn", "hosting", "datacenter", "data center", "cloud", "server",
    ];
    if ISP.iter().any(|k| o.contains(k)) {
        OrgKind::HomeIsp
    } else if VPN.iter().any(|k| o.contains(k)) {
        OrgKind::Vpn
    } else {
        OrgKind::Unknown
    }
}

#[cfg(test)]
mod org_tests {
    use super::{goal_met, in_window, kill_decision, org_kind, OrgKind, Settings};
    use chrono::NaiveTime;
    #[test]
    fn kill_switch_decisions() {
        let up = |v4: Option<&str>| Some((v4.map(String::from), None));
        // No adapter picked: hold only with the kill switch on.
        assert!(kill_decision("", None, true, true).hold);
        assert!(!kill_decision("", None, false, true).hold);
        // Adapter up with an address: run, bound to it.
        let d = kill_decision("wg0", up(Some("10.2.0.2")), true, true);
        assert_eq!((d.hold, d.ip.as_deref()), (false, Some("10.2.0.2")));
        // Adapter gone: hold, and nothing to bind to.
        let d = kill_decision("wg0", None, true, true);
        assert!(d.hold && d.ip.is_none() && d.reason.contains("down"));
        // Gone but kill switch off: don't hold.
        assert!(!kill_decision("wg0", None, false, true).hold);
        // Up but no IPv4, IPv6 disabled: no usable address, hold.
        let d = kill_decision("wg0", Some((None, Some("fd00::2".into()))), true, true);
        assert!(d.hold && d.ip.is_none());
        // Same with IPv6 allowed: bind to IPv6.
        let d = kill_decision("wg0", Some((None, Some("fd00::2".into()))), true, false);
        assert_eq!((d.hold, d.ip.as_deref()), (false, Some("fd00::2")));
    }

    #[test]
    fn turtle_windows() {
        let t = |s: &str| NaiveTime::parse_from_str(s, "%H:%M").unwrap();
        let weekdays = [true, true, true, true, true, false, false];
        // Daytime window, Monday.
        assert!(in_window("09:00", "17:00", &weekdays, 0, t("12:00")));
        assert!(!in_window("09:00", "17:00", &weekdays, 0, t("17:00")));
        assert!(!in_window("09:00", "17:00", &weekdays, 5, t("12:00"))); // Saturday off
        // Overnight Friday 22:00 to Saturday 06:00 belongs to Friday.
        assert!(in_window("22:00", "06:00", &weekdays, 4, t("23:30")));
        assert!(in_window("22:00", "06:00", &weekdays, 5, t("03:00")));
        // Saturday night isn't on, so Sunday early morning isn't either.
        assert!(!in_window("22:00", "06:00", &weekdays, 6, t("03:00")));
        // Bad times never match.
        assert!(!in_window("late", "06:00", &weekdays, 0, t("23:00")));
    }

    #[test]
    fn seeding_goals() {
        let mut s = Settings::default();
        s.ratio_limit = 2.0;
        s.seed_hours = 0.0;
        s.private_honor_seed = true;
        s.private_min_seed_hours = 72.0;
        assert!(!goal_met(2, false, 0, 5.0, &s)); // still downloading
        assert!(goal_met(4, false, 10, 2.0, &s));
        assert!(!goal_met(4, false, 10, 1.9, &s));
        // Private: ratio met, but not seeded 72 h yet.
        assert!(!goal_met(4, true, 3600, 3.0, &s));
        assert!(goal_met(4, true, 73 * 3600, 3.0, &s));
        // Time limit alone.
        s.ratio_limit = 0.0;
        s.seed_hours = 10.0;
        assert!(goal_met(4, false, 10 * 3600, 0.1, &s));
        assert!(!goal_met(4, false, 9 * 3600, 99.0, &s));
    }

    #[test]
    fn orgs() {
        assert_eq!(org_kind("M247 Europe SRL"), OrgKind::Vpn);
        assert_eq!(org_kind("Proton AG"), OrgKind::Vpn);
        assert_eq!(org_kind("Datacamp Limited"), OrgKind::Vpn);
        assert_eq!(org_kind("Charter Communications Inc"), OrgKind::HomeIsp);
        assert_eq!(org_kind("Comcast Cable Communications, LLC"), OrgKind::HomeIsp);
        assert_eq!(org_kind("Some Small Telco"), OrgKind::Unknown);
    }
}

#[derive(Clone, Debug)]
pub struct FeedStatus {
    pub checked: String,
    pub result: Result<usize, String>,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub started: Instant,
    pub torrents: Vec<TorrentView>,
    pub dl_rate: i64,
    pub ul_rate: i64,
    pub files_hash: Option<String>,
    pub files: Vec<FileEntry>,
    pub trackers: Vec<String>,
    pub user_paused: bool,
    pub kill_hold: bool,
    pub kill_reason: String,
    pub adapter_ip: Option<String>,
    pub listen_port: i32,
    pub external_port: i32,
    pub listen_error: String,
    pub incoming_seen: bool,
    pub turtle_active: bool,
    pub leak: Option<LeakResult>,
    pub leak_checking: bool,
    pub rss_items: Vec<FeedItem>,
    pub rss_status: HashMap<String, FeedStatus>,
    pub rss_checking: bool,
    pub blocklist_count: usize,
    pub blocklist_status: String,
    pub restart_needed: bool,
    pub engine_error: Option<String>,
    pub anonymous_effective: bool,
    pub toast: Option<(String, Instant)>,
    /// Worth a Windows notification: (title, body, when).
    pub alert: Option<(String, String, Instant)>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            torrents: Vec::new(),
            dl_rate: 0,
            ul_rate: 0,
            files_hash: None,
            files: Vec::new(),
            trackers: Vec::new(),
            user_paused: false,
            kill_hold: false,
            kill_reason: String::new(),
            adapter_ip: None,
            listen_port: 0,
            external_port: 0,
            listen_error: String::new(),
            incoming_seen: false,
            turtle_active: false,
            leak: None,
            leak_checking: false,
            rss_items: Vec::new(),
            rss_status: HashMap::new(),
            rss_checking: false,
            blocklist_count: 0,
            blocklist_status: String::new(),
            restart_needed: false,
            engine_error: None,
            anonymous_effective: true,
            toast: None,
            alert: None,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Meta {
    category: String,
    /// Where finished files move to when "keep unfinished separate" is on.
    final_path: Option<String>,
    /// The seeding goal already fired; don't fire again if the user resumes.
    seed_rule_done: bool,
    #[serde(default)]
    stopped: bool,
    /// Added with no folder and no name yet (a magnet without one): pick a
    /// matching folder once the name arrives.
    #[serde(default)]
    match_pending: bool,
    /// When the user removed it, finished, for Midgar/Turks to file (unix secs).
    #[serde(default)]
    handoff_since: Option<u64>,
}

fn meta_path() -> PathBuf {
    crate::settings::data_dir().join("torrents.json")
}

fn load_meta() -> HashMap<String, Meta> {
    std::fs::read_to_string(meta_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

#[derive(Clone)]
pub struct CoreHandle {
    pub tx: Sender<Cmd>,
    pub snap: Arc<Mutex<Snapshot>>,
}

impl CoreHandle {
    pub fn send(&self, cmd: Cmd) {
        let _ = self.tx.send(cmd);
    }
    pub fn snapshot(&self) -> Snapshot {
        self.snap.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// What the user sees: without downloads they removed that are waiting
    /// for Midgar/Turks to file them.
    pub fn list_snapshot(&self) -> Snapshot {
        let mut s = self.snapshot();
        s.torrents.retain(|t| !t.handoff);
        s
    }
}

pub fn start(settings: Settings) -> (CoreHandle, std::thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let snap = Arc::new(Mutex::new(Snapshot::default()));
    let handle = CoreHandle { tx: tx.clone(), snap: Arc::clone(&snap) };
    let join = std::thread::Builder::new()
        .name("lifestream-core".into())
        .spawn(move || Core::new(settings, rx, tx, snap).run())
        .expect("couldn't start the core thread");
    (handle, join)
}

/// Results from helper threads.
enum Bg {
    Rss(String, Result<Vec<FeedItem>, String>),
    RssDone,
    Blocklist(Result<Vec<ffi::IpRange>, String>),
    Leak(LeakResult),
    Download { url: String, category: String, data: Result<Vec<u8>, String> },
}

struct Core {
    /// Per torrent: when it last got data (or wasn't trying to), and how much it had.
    stall: HashMap<String, (Instant, i64)>,
    settings: Settings,
    rx: Receiver<Cmd>,
    tx: Sender<Cmd>,
    bg_tx: Sender<Bg>,
    bg_rx: Receiver<Bg>,
    snap: Arc<Mutex<Snapshot>>,
    engine: Option<cxx::UniquePtr<Engine>>,
    meta: HashMap<String, Meta>,
    pex_at_start: bool,

    user_paused: bool,
    kill_hold: bool,
    kill_reason: String,
    applied: Option<LtSettings>,
    adapter_ip: Option<String>,
    turtle_active: bool,
    watch_files: Option<String>,
    incoming_seen: bool,
    last_external_port: i32,

    rss_history: RssHistory,
    rss_items: Vec<FeedItem>,
    rss_status: HashMap<String, FeedStatus>,
    rss_last_check: Option<Instant>,
    rss_checking: bool,
    blocklist_count: usize,
    blocklist_status: String,
    leak: Option<LeakResult>,
    leak_checking: bool,
    toast: Option<(String, Instant)>,
    alert: Option<(String, String, Instant)>,
    started: Instant,
}

impl Core {
    fn new(settings: Settings, rx: Receiver<Cmd>, tx: Sender<Cmd>, snap: Arc<Mutex<Snapshot>>) -> Self {
        let (bg_tx, bg_rx) = mpsc::channel();
        Self {
            pex_at_start: settings.pex,
            settings,
            rx,
            tx,
            bg_tx,
            bg_rx,
            snap,
            engine: None,
            meta: load_meta(),
            user_paused: false,
            stall: HashMap::new(),
            kill_hold: false,
            kill_reason: String::new(),
            applied: None,
            adapter_ip: None,
            turtle_active: false,
            watch_files: None,
            incoming_seen: false,
            last_external_port: 0,
            rss_history: RssHistory::load(),
            rss_items: Vec::new(),
            rss_status: HashMap::new(),
            rss_last_check: None,
            rss_checking: false,
            blocklist_count: 0,
            blocklist_status: String::new(),
            leak: None,
            leak_checking: false,
            toast: None,
            alert: None,
            started: Instant::now(),
        }
    }

    fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
    }

    /// An in-app toast plus a Windows notification (if turned on).
    fn alert(&mut self, title: impl Into<String>, body: impl Into<String>) {
        let (title, body) = (title.into(), body.into());
        self.toast(if body.is_empty() { title.clone() } else { format!("{title}: {body}") });
        self.alert = Some((title, body, Instant::now()));
    }

    fn engine(&mut self) -> Option<std::pin::Pin<&mut Engine>> {
        self.engine.as_mut().and_then(|e| e.as_mut())
    }

    // ---------------------------------------------------------------- settings

    /// The adapter state decides whether we may touch the network at all.
    fn evaluate_adapter(&mut self) {
        let s = &self.settings;
        let found = if s.adapter.is_empty() {
            None
        } else {
            crate::netif::find(&s.adapter).map(|a| (a.ipv4.map(|v| v.to_string()), a.ipv6.map(|v| v.to_string())))
        };
        let KillDecision { hold, reason, ip } = kill_decision(&s.adapter, found, s.kill_switch, s.disable_ipv6);
        if hold != self.kill_hold {
            if hold {
                applog::warn(format!("Kill switch: {reason}"));
                self.alert("Kill switch tripped", "Downloads are paused until the VPN is back.");
            } else if self.kill_hold {
                applog::info("Kill switch: adapter is back, resuming.");
                // The VPN may have reconnected to a different server.
                self.leak = None;
                self.alert("VPN is back", "Downloads are resuming.");
            }
        }
        self.kill_hold = hold;
        self.kill_reason = reason;
        self.adapter_ip = ip;
    }

    fn in_turtle_window(&self) -> bool {
        let s = &self.settings;
        if !s.turtle_schedule {
            return false;
        }
        let now = Local::now();
        in_window(&s.turtle_from, &s.turtle_to, &s.turtle_days, now.weekday().num_days_from_monday() as usize, now.time())
    }

    fn any_private_active(&self) -> bool {
        self.snap
            .lock()
            .map(|s| s.torrents.iter().any(|t| t.info.is_private && !t.info.paused))
            .unwrap_or(false)
    }

    fn build_lt(&self) -> LtSettings {
        let s = &self.settings;
        let kb = |v: i32| if v <= 0 { 0 } else { v.saturating_mul(1024) };
        let (dl, ul) = if self.turtle_active {
            (kb(s.turtle_dl_kb), kb(s.turtle_ul_kb))
        } else {
            (kb(s.dl_limit_kb), kb(s.ul_limit_kb))
        };
        let port = s.listen_port;
        let (listen, outgoing) = if self.kill_hold {
            // Nowhere to go: even DHT can't leak out of loopback.
            (format!("127.0.0.1:{port}"), "127.0.0.1".to_string())
        } else if s.bind_only && self.adapter_ip.is_some() {
            let ip = self.adapter_ip.clone().unwrap();
            let listen = if ip.contains(':') { format!("[{ip}]:{port}") } else { format!("{ip}:{port}") };
            // On Linux, tie outgoing connections to the tunnel device itself (SO_BINDTODEVICE),
            // not just its address: if the tunnel goes away they can't send at all, rather than
            // falling back to another route in the moment before the kill switch notices.
            let outgoing = if cfg!(target_os = "linux") && !s.adapter.is_empty() { s.adapter.clone() } else { ip };
            (listen, outgoing)
        } else if s.disable_ipv6 {
            (format!("0.0.0.0:{port}"), String::new())
        } else {
            (format!("0.0.0.0:{port},[::]:{port}"), String::new())
        };
        let anonymous = s.anonymous_mode && !(s.private_real_name && self.any_private_active());
        let version = env!("CARGO_PKG_VERSION");
        LtSettings {
            download_limit: dl,
            upload_limit: ul,
            connections_limit: s.max_peers_global.max(10),
            unchoke_slots: s.upload_slots_global.max(1),
            active_downloads: s.active_downloads.max(1),
            active_seeds: s.active_seeds.max(0),
            active_limit: (s.active_downloads + s.active_seeds).max(2),
            listen_interfaces: listen,
            outgoing_interfaces: outgoing,
            enable_dht: s.dht && !self.kill_hold,
            enable_lsd: s.lsd && !self.kill_hold,
            enable_upnp: s.upnp && !self.kill_hold,
            enable_natpmp: s.natpmp && !self.kill_hold,
            encryption: s.encryption,
            anonymous_mode: anonymous,
            user_agent: format!("Lifestream/{version}"),
            peer_fingerprint: "-LS0100-".into(),
            proxy_type: s.proxy_type,
            proxy_host: s.proxy_host.clone(),
            proxy_port: s.proxy_port,
            proxy_user: s.proxy_user.clone(),
            proxy_pass: s.proxy_pass.clone(),
            proxy_peers: s.proxy_peers,
            proxy_trackers: s.proxy_trackers,
        }
    }

    fn lt_eq(a: &LtSettings, b: &LtSettings) -> bool {
        format!("{a:?}") == format!("{b:?}")
    }

    /// Push the current state into the engine if anything changed.
    fn sync_engine(&mut self) {
        let want = self.build_lt();
        let changed = self.applied.as_ref().map(|a| !Self::lt_eq(a, &want)).unwrap_or(true);
        let should_pause = self.user_paused || self.kill_hold;
        let anon = want.anonymous_mode;
        if let Some(mut e) = self.engine() {
            if should_pause && !e.session_paused() {
                e.as_mut().pause_session();
            }
            if changed {
                e.as_mut().apply_settings(&want);
            }
            if !should_pause && e.session_paused() {
                e.as_mut().resume_session();
            }
        }
        if changed {
            self.applied = Some(want);
        }
        if let Ok(mut s) = self.snap.lock() {
            s.anonymous_effective = anon;
        }
    }

    fn apply_settings(&mut self, new: Settings) {
        let blocklist_changed = new.blocklist_url != self.settings.blocklist_url;
        let per_torrent_changed = new.max_peers_torrent != self.settings.max_peers_torrent
            || new.upload_slots_torrent != self.settings.upload_slots_torrent;
        self.settings = new;
        self.settings.save();
        crate::rpc::set_credentials(&self.settings.rpc_username, &self.settings.rpc_password);
        self.evaluate_adapter();
        self.turtle_active = self.settings.turtle_manual || self.in_turtle_window();
        self.sync_engine();
        if per_torrent_changed {
            let hashes: Vec<String> = self.current_hashes();
            let (c, u) = (self.settings.max_peers_torrent, self.settings.upload_slots_torrent);
            if let Some(mut e) = self.engine() {
                for h in &hashes {
                    e.as_mut().set_torrent_limits(h, c, u);
                }
            }
        }
        if blocklist_changed {
            if self.settings.blocklist_url.trim().is_empty() {
                crate::blocklist::clear_cache();
                self.blocklist_count = 0;
                self.blocklist_status = "No blocklist.".into();
                if let Some(e) = self.engine() {
                    e.set_ip_filter(&Vec::new());
                }
            } else {
                self.update_blocklist();
            }
        }
        #[cfg(windows)]
        crate::winint::set_autostart(self.settings.start_with_windows);
    }

    fn current_hashes(&self) -> Vec<String> {
        self.snap
            .lock()
            .map(|s| s.torrents.iter().map(|t| t.info.hash.clone()).collect())
            .unwrap_or_default()
    }

    // ---------------------------------------------------------------- adding

    /// Where a new torrent goes: the folder picked for it, else its
    /// category's folder, else a matching folder (by name), else the default.
    fn destination(&self, category: &str, picked: Option<String>, name: Option<&str>) -> (String, bool) {
        if let Some(p) = picked.filter(|p| !p.trim().is_empty()) {
            return (p, false);
        }
        let has_category_folder =
            self.settings.categories.iter().any(|c| c.name == category && !c.path.trim().is_empty());
        if !has_category_folder && !self.settings.match_folders.is_empty() {
            match name {
                Some(n) => {
                    if let Some(found) = crate::folder_match::find(&self.settings.match_folders, n) {
                        applog::info(format!("Saving \"{n}\" in its matching folder {found}"));
                        return (found, false);
                    }
                }
                // No name yet: decide when it arrives.
                None => return (self.settings.path_for_category(category), true),
            }
        }
        (self.settings.path_for_category(category), false)
    }

    fn add_options(&self, choice: AddChoice, final_path: String) -> (AddOptions, Option<String>) {
        let (save_path, final_dest) = if self.settings.incomplete_enabled
            && !self.settings.incomplete_dir.trim().is_empty()
            && !choice.skip_check
        {
            (self.settings.incomplete_dir.clone(), Some(final_path))
        } else {
            (final_path, None)
        };
        let _ = std::fs::create_dir_all(&save_path);
        (
            AddOptions {
                save_path,
                paused: choice.paused,
                sequential: choice.sequential,
                first_last: choice.first_last,
                seed_mode: choice.skip_check,
                max_connections: self.settings.max_peers_torrent,
                max_uploads: self.settings.upload_slots_torrent,
                use_priorities: false,
                file_priorities: Vec::new(),
            },
            final_dest,
        )
    }

    fn default_choice(&self) -> AddChoice {
        AddChoice {
            paused: self.settings.start_paused,
            sequential: self.settings.default_sequential,
            first_last: self.settings.default_first_last,
            skip_check: false,
        }
    }

    fn remember(&mut self, hash: &str, category: &str, final_path: Option<String>) {
        self.meta.insert(
            hash.to_string(),
            Meta { category: category.to_string(), final_path, seed_rule_done: false, stopped: false, match_pending: false, handoff_since: None },
        );
        self.save_meta();
    }

    fn set_stopped(&mut self, hash: &str, stopped: bool) {
        let m = self.meta.entry(hash.to_string()).or_default();
        if m.stopped != stopped {
            m.stopped = stopped;
            self.save_meta();
        }
    }

    fn save_meta(&self) {
        if let Ok(t) = serde_json::to_string_pretty(&self.meta) {
            let _ = std::fs::write(meta_path(), t);
        }
    }

    fn add_magnet(&mut self, uri: &str, category: &str, choice: AddChoice, picked: Option<String>) -> Result<String, String> {
        let name = crate::folder_match::magnet_name(uri);
        let (dest, pending) = self.destination(category, picked, name.as_deref());
        let (opts, final_path) = self.add_options(choice, dest);
        let e = self.engine().ok_or("The torrent engine isn't running.")?;
        let hash = e.add_magnet(uri.trim(), &opts).map_err(|e| e.what().to_string())?;
        self.remember(&hash, category, final_path);
        if pending {
            if let Some(m) = self.meta.get_mut(&hash) {
                m.match_pending = true;
            }
            self.save_meta();
        }
        Ok(hash)
    }

    fn add_bytes(
        &mut self,
        data: &[u8],
        category: &str,
        choice: AddChoice,
        priorities: Option<Vec<u8>>,
        picked: Option<String>,
    ) -> Result<String, String> {
        let name = ffi::parse_torrent(data).ok().map(|p| p.name);
        let (dest, _) = self.destination(category, picked, name.as_deref());
        let (mut opts, final_path) = self.add_options(choice, dest);
        if let Some(p) = priorities {
            opts.use_priorities = true;
            opts.file_priorities = p;
        }
        let e = self.engine().ok_or("The torrent engine isn't running.")?;
        let hash = e.add_torrent_bytes(data, &opts).map_err(|e| e.what().to_string())?;
        self.remember(&hash, category, final_path);
        Ok(hash)
    }

    fn report_add(&mut self, what: &str, r: Result<String, String>) {
        match r {
            Ok(_) => {
                applog::info(format!("Added {what}"));
                self.toast(format!("Added {what}"));
            }
            Err(e) => {
                applog::error(format!("Couldn't add {what}: {e}"));
                self.toast(format!("Couldn't add: {e}"));
            }
        }
    }

    fn download_torrent_url(&self, url: String, category: String) {
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let data = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(45))
                .user_agent("Mozilla/5.0")
                .build()
                .and_then(|c| c.get(&url).send())
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.bytes())
                .map(|b| b.to_vec())
                .map_err(|e| e.to_string());
            let _ = tx.send(Bg::Download { url, category, data });
        });
    }

    // ---------------------------------------------------------------- commands

    fn handle(&mut self, cmd: Cmd) -> bool {
        match cmd {
            Cmd::ApplySettings(s) => self.apply_settings(*s),
            Cmd::AddMagnet { uri, category, choice, save_path } => {
                let r = self.add_magnet(&uri, &category, choice, save_path);
                self.report_add("magnet link", r);
            }
            Cmd::AddTorrent { data, category, choice, priorities, save_path } => {
                let r = self.add_bytes(&data, &category, choice, priorities, save_path);
                self.report_add("torrent", r);
            }
            Cmd::AddFromUrl { url, category } => {
                if url.trim_start().starts_with("magnet:") {
                    let c = self.default_choice();
                    let r = self.add_magnet(&url, &category, c, None);
                    self.report_add("magnet link", r);
                } else {
                    self.download_torrent_url(url, category);
                }
            }
            Cmd::RemoteAdd { magnet, data, category, save_path, paused, reply } => {
                // Already in the list? Transmission calls that a duplicate, not an error,
                // and apps like Midgar treat an error as a failed download.
                let wanted = match (&magnet, &data) {
                    (Some(m), _) => crate::rpc::magnet_hash(m),
                    (None, Some(d)) => ffi::parse_torrent(d).ok().map(|p| if p.hash_v1.is_empty() { p.hash } else { p.hash_v1 }),
                    _ => None,
                };
                if let Some(w) = &wanted {
                    let existing = self.engine.as_ref().map(|e| e.torrents()).unwrap_or_default();
                    if existing.iter().any(|t| t.hash_v1.eq_ignore_ascii_case(w) || t.hash.eq_ignore_ascii_case(w)) {
                        let _ = reply.send(Ok((w.clone(), true)));
                        return true;
                    }
                }
                let mut c = self.default_choice();
                c.paused = paused;
                let r = match (magnet, data) {
                    (Some(m), _) => self.add_magnet(&m, &category, c, save_path),
                    (None, Some(d)) => self.add_bytes(&d, &category, c, None, save_path),
                    _ => Err("Nothing to add".into()),
                };
                let r = r.map(|h| {
                    let info = self.engine().map(|e| e.torrents()).unwrap_or_default().into_iter().find(|t| t.hash == h);
                    let name = info.as_ref().map(|t| t.name.clone()).unwrap_or_default();
                    applog::info(format!("Added from remote control: {}", if name.is_empty() { h.clone() } else { name.clone() }));
                    self.toast(format!("Added by remote control: {}", if name.is_empty() { "a torrent".into() } else { name }));
                    let v1 = info.map(|t| t.hash_v1).filter(|v| !v.is_empty());
                    (wanted.or(v1).unwrap_or(h), false)
                });
                let _ = reply.send(r);
            }
            Cmd::SetCategory { hash, category } => {
                if let Some(m) = self.meta.get_mut(&hash) {
                    m.category = category;
                } else {
                    self.meta.insert(hash, Meta { category, ..Default::default() });
                }
                self.save_meta();
            }
            Cmd::Pause(h) => {
                if let Some(e) = self.engine() {
                    e.pause_torrent(&h)
                }
                self.set_stopped(&h, false);
            }
            Cmd::Resume(h) => {
                if let Some(e) = self.engine() {
                    e.resume_torrent(&h)
                }
                self.set_stopped(&h, false);
            }
            Cmd::ForceStart(h) => {
                if let Some(e) = self.engine() {
                    e.force_start(&h)
                }
                self.set_stopped(&h, false);
            }
            Cmd::Remove { hash, delete_files, by_user } => {
                if by_user && !delete_files && self.hand_off(&hash) {
                    return true;
                }
                if let Some(e) = self.engine() {
                    e.remove_torrent(&hash, delete_files);
                }
                self.meta.remove(&hash);
                self.save_meta();
                applog::info(if delete_files { "Removed torrent and deleted its files." } else { "Removed torrent (files kept)." });
            }
            Cmd::Recheck(h) => {
                if let Some(e) = self.engine() {
                    e.recheck(&h)
                }
            }
            Cmd::Sequential(h, on) => {
                if let Some(e) = self.engine() {
                    e.set_sequential(&h, on)
                }
            }
            Cmd::SuperSeed(h, on) => {
                if let Some(e) = self.engine() {
                    e.set_super_seeding(&h, on)
                }
            }
            Cmd::FirstLast(h) => {
                if let Some(e) = self.engine() {
                    e.set_first_last(&h)
                }
            }
            Cmd::QueueTop(h) => {
                if let Some(e) = self.engine() {
                    e.queue_top(&h)
                }
            }
            Cmd::Move { hash, path } => {
                let path = path.trim().to_string();
                if path.is_empty() {
                    return true;
                }
                if let Err(e) = std::fs::create_dir_all(&path) {
                    self.toast(format!("Couldn't use {path}: {e}"));
                    return true;
                }
                if let Some(e) = self.engine() {
                    e.move_storage(&hash, &path);
                }
                // A later "finished" move would undo this one.
                if let Some(m) = self.meta.get_mut(&hash) {
                    m.final_path = None;
                    m.match_pending = false;
                }
                self.save_meta();
                applog::info(format!("Moving a download to {path}"));
                self.toast(format!("Moving to {path}"));
            }
            Cmd::QueueSet(h, pos) => {
                if let Some(e) = self.engine() {
                    e.queue_set(&h, pos)
                }
            }
            Cmd::FilePriority { hash, index, priority } => {
                if let Some(e) = self.engine() {
                    e.set_file_priority(&hash, index, priority)
                }
            }
            Cmd::AddTracker(h, url) => {
                if let Some(e) = self.engine() {
                    e.add_tracker(&h, &url)
                }
            }
            Cmd::WatchFiles(h) => self.watch_files = h,
            Cmd::RemoveAllKeepFiles => {
                let all: Vec<TorrentInfo> = self.engine().map(|e| e.torrents()).unwrap_or_default();
                let mut handed = 0;
                let mut hashes = Vec::new();
                for t in all {
                    if self.meta.get(&t.hash).is_some_and(|m| m.handoff_since.is_some()) {
                        continue; // already waiting
                    }
                    if is_complete(&t) && self.hand_off(&t.hash) {
                        handed += 1;
                    } else {
                        hashes.push(t.hash);
                    }
                }
                for h in &hashes {
                    if let Some(e) = self.engine() {
                        e.remove_torrent(h, false);
                    }
                }
                for h in &hashes {
                    self.meta.remove(h);
                }
                self.save_meta();
                applog::info(format!("Removed all: {handed} finished handed to Midgar/Turks, {} removed with files kept.", hashes.len()));
            }
            Cmd::PauseAll => {
                self.user_paused = true;
                self.sync_engine();
                applog::info("Paused everything.");
            }
            Cmd::ResumeAll => {
                self.user_paused = false;
                self.sync_engine();
                applog::info("Resumed everything.");
            }
            Cmd::SetTurtle(on) => {
                self.settings.turtle_manual = on;
                self.settings.save();
                self.turtle_active = on || self.in_turtle_window();
                self.sync_engine();
            }
            Cmd::SetRss(on) => {
                self.settings.rss_enabled = on;
                self.settings.save();
            }
            Cmd::RssCheckNow => self.check_rss(true),
            Cmd::CopyMagnet(h) => {
                if let Some(e) = self.engine.as_ref() {
                    let link = e.magnet_link(&h);
                    #[cfg(feature = "gui")]
                    if let Ok(mut c) = arboard::Clipboard::new() {
                        let _ = c.set_text(link);
                    }
                    #[cfg(not(feature = "gui"))]
                    let _ = link;
                }
                self.toast("Magnet link copied");
            }
            Cmd::CopyMagnets(hashes) => {
                if let Some(e) = self.engine.as_ref() {
                    let links: Vec<String> = hashes.iter().map(|h| e.magnet_link(h)).collect();
                    #[cfg(feature = "gui")]
                    if let Ok(mut c) = arboard::Clipboard::new() {
                        let _ = c.set_text(links.join("\n"));
                    }
                    #[cfg(not(feature = "gui"))]
                    let _ = links;
                }
                self.toast(format!("{} magnet links copied", hashes.len()));
            }
            Cmd::UpdateBlocklist => self.update_blocklist(),
            Cmd::LeakCheck => self.leak_check(),
            Cmd::SaveNow => {
                if let Some(e) = self.engine() {
                    e.request_resume_save(true)
                }
            }
            Cmd::Shutdown => return false,
        }
        true
    }

    // ---------------------------------------------------------------- helpers

    fn leak_check(&mut self) {
        if self.leak_checking {
            return;
        }
        self.leak_checking = true;
        let tx = self.bg_tx.clone();
        let bound = if self.settings.bind_only { self.adapter_ip.clone() } else { None };
        std::thread::spawn(move || {
            let local = bound.as_ref().and_then(|ip| ip.parse::<std::net::IpAddr>().ok());
            let torrent = local.map(|ip| std::thread::spawn(move || lookup_ip(Some(ip))));
            let normal = lookup_ip(None);
            let torrent = torrent.map(|h| h.join().unwrap_or_else(|_| Err("check crashed".into())));
            let _ = tx.send(Bg::Leak(LeakResult { normal, torrent, bound_ip: bound }));
        });
    }

    fn update_blocklist(&mut self) {
        let url = self.settings.blocklist_url.trim().to_string();
        if url.is_empty() {
            return;
        }
        self.blocklist_status = "Downloading…".into();
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Bg::Blocklist(crate::blocklist::download(&url)));
        });
    }

    fn check_rss(&mut self, forced: bool) {
        if self.rss_checking {
            return;
        }
        let due = match self.rss_last_check {
            None => true,
            Some(t) => t.elapsed() >= Duration::from_secs(self.settings.rss_interval_min.max(5) as u64 * 60),
        };
        if !forced && (!due || !self.settings.rss_enabled) {
            return;
        }
        let feeds: Vec<_> = self.settings.feeds.iter().filter(|f| f.enabled).cloned().collect();
        self.rss_last_check = Some(Instant::now());
        if feeds.is_empty() {
            return;
        }
        self.rss_checking = true;
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            for feed in feeds {
                let r = crate::rss::fetch(&feed);
                let _ = tx.send(Bg::Rss(feed.name.clone(), r));
            }
            let _ = tx.send(Bg::RssDone);
        });
    }

    fn run_rss_rules(&mut self) {
        if !self.settings.rss_enabled {
            return;
        }
        let rules: Vec<_> = self.settings.rules.iter().filter(|r| r.enabled).cloned().collect();
        let items = self.rss_items.clone();
        let mut changed = false;
        for item in &items {
            if self.rss_history.seen.contains(&item.guid) {
                continue;
            }
            for rule in &rules {
                match crate::rss::rule_matches(rule, item) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(e) => {
                        applog::warn(format!("RSS rule \"{}\": {e}", rule.name));
                        continue;
                    }
                }
                if rule.skip_duplicates {
                    if let Some(key) = crate::rss::episode_key(&item.title) {
                        let set = self.rss_history.episodes.entry(rule.name.clone()).or_default();
                        if !set.insert(key) {
                            applog::info(format!("RSS: skipped duplicate {}", item.title));
                            break;
                        }
                    }
                }
                applog::info(format!("RSS rule \"{}\" grabbed {}", rule.name, item.title));
                let _ = self.tx.send(Cmd::AddFromUrl { url: item.link.clone(), category: String::new() });
                break;
            }
            self.rss_history.seen.insert(item.guid.clone());
            changed = true;
        }
        if changed {
            self.rss_history.save();
        }
    }

    fn handle_bg(&mut self, bg: Bg) {
        match bg {
            Bg::Rss(name, r) => {
                let checked = Local::now().format("%H:%M").to_string();
                match r {
                    Ok(items) => {
                        let n = items.len();
                        self.rss_items.retain(|i| i.feed != name);
                        self.rss_items.extend(items);
                        self.rss_status.insert(name, FeedStatus { checked, result: Ok(n) });
                    }
                    Err(e) => {
                        applog::warn(format!("RSS feed \"{name}\": {e}"));
                        self.rss_status.insert(name, FeedStatus { checked, result: Err(e) });
                    }
                }
            }
            Bg::RssDone => {
                self.rss_checking = false;
                self.run_rss_rules();
            }
            Bg::Blocklist(r) => match r {
                Ok(ranges) => {
                    self.blocklist_count = ranges.len();
                    self.blocklist_status = format!("{} ranges loaded.", ranges.len());
                    self.settings.blocklist_last_update = chrono::Utc::now().timestamp();
                    self.settings.save();
                    if let Some(e) = self.engine() {
                        e.set_ip_filter(&ranges);
                    }
                    applog::info(format!("Blocklist updated: {} ranges", ranges.len()));
                }
                Err(e) => {
                    self.blocklist_status = format!("Update failed: {e}");
                    applog::warn(format!("Blocklist: {e}"));
                }
            },
            Bg::Leak(r) => {
                self.leak_checking = false;
                self.leak = Some(r);
            }
            Bg::Download { url, category, data } => match data {
                Ok(bytes) => {
                    let c = self.default_choice();
                    let r = self.add_bytes(&bytes, &category, c, None, None);
                    self.report_add("torrent from feed", r);
                }
                Err(e) => applog::error(format!("Couldn't download {url}: {e}")),
            },
        }
    }

    /// A magnet added without a name now has one: move it to its matching
    /// folder, if there is one. Nothing has downloaded yet, so it's instant.
    fn place_by_name(&mut self, hash: &str) {
        if !self.meta.get(hash).is_some_and(|m| m.match_pending) {
            return;
        }
        if let Some(m) = self.meta.get_mut(hash) {
            m.match_pending = false;
        }
        let name = self.engine().and_then(|e| e.torrents().into_iter().find(|t| t.hash == hash).map(|t| t.name));
        let found = name.as_deref().and_then(|n| crate::folder_match::find(&self.settings.match_folders, n));
        if let (Some(n), Some(dest)) = (name, found) {
            applog::info(format!("Saving \"{n}\" in its matching folder {dest}"));
            let separate = self.meta.get(hash).is_some_and(|m| m.final_path.is_some());
            if separate {
                // It finishes in the unfinished folder, then moves here.
                if let Some(m) = self.meta.get_mut(hash) {
                    m.final_path = Some(dest);
                }
            } else {
                let _ = std::fs::create_dir_all(&dest);
                if let Some(e) = self.engine() {
                    e.move_storage(hash, &dest);
                }
            }
        }
        self.save_meta();
    }

    fn handle_alert(&mut self, line: &str) {
        let mut parts = line.splitn(3, '|');
        let kind = parts.next().unwrap_or("");
        let hash = parts.next().unwrap_or("").to_string();
        let msg = parts.next().unwrap_or("").to_string();
        match kind {
            "FINISHED" => {
                // Already-complete torrents report "finished" again when they load.
                if self.started.elapsed() > Duration::from_secs(20) {
                    applog::info(format!("Finished: {msg}"));
                    self.alert("Download finished", msg.clone());
                }
                let dest = self.meta.get(&hash).and_then(|m| m.final_path.clone());
                if let Some(dest) = dest {
                    if let Some(e) = self.engine() {
                        e.move_storage(&hash, &dest);
                    }
                    if let Some(m) = self.meta.get_mut(&hash) {
                        m.final_path = None;
                    }
                    self.save_meta();
                }
            }
            "PORTMAP" => {
                let port: i32 = msg.split('|').next().and_then(|p| p.parse().ok()).unwrap_or(0);
                applog::info(msg.split('|').nth(1).unwrap_or("").to_string());
                if self.settings.follow_vpn_port
                    && port > 0
                    && port != self.settings.listen_port as i32
                    && port != self.last_external_port
                {
                    self.last_external_port = port;
                    applog::info(format!("VPN forwarded port {port}; listening on it now."));
                    self.settings.listen_port = port as u16;
                    self.settings.save();
                    self.sync_engine();
                }
            }
            "ERROR" => applog::error(msg),
            "METADATA" => {
                applog::info(msg);
                self.place_by_name(&hash);
            }
            "MOVED" | "LOG" => applog::info(msg),
            _ => {}
        }
    }

    fn apply_seed_rules(&mut self, torrents: &[TorrentView]) {
        let s = self.settings.clone();
        let mut fired = Vec::new();
        for t in torrents {
            if !t.seed_goal_met || t.info.paused {
                continue;
            }
            if self.meta.get(&t.info.hash).map(|m| m.seed_rule_done).unwrap_or(false) {
                continue;
            }
            fired.push((t.info.hash.clone(), t.info.name.clone()));
        }
        for (hash, name) in fired {
            let meta = self.meta.entry(hash.clone()).or_default();
            meta.seed_rule_done = true;
            match s.seed_action {
                SeedAction::Pause => {
                    applog::info(format!("Seeding goal reached, paused: {name}"));
                    if let Some(e) = self.engine() {
                        e.pause_torrent(&hash);
                    }
                }
                SeedAction::Remove | SeedAction::RemoveAndDelete => {
                    let del = s.seed_action == SeedAction::RemoveAndDelete;
                    applog::info(format!("Seeding goal reached, removed: {name}"));
                    if let Some(e) = self.engine() {
                        e.remove_torrent(&hash, del);
                    }
                    self.meta.remove(&hash);
                }
            }
            self.save_meta();
        }
    }

    /// Take a finished download off the list without leaving its files behind:
    /// pause it and report it as done seeding, so the app that grabbed it
    /// (Midgar or Turks) files it, if it hasn't yet, and removes it with its
    /// files. False if it isn't finished (then it's removed as asked).
    fn hand_off(&mut self, hash: &str) -> bool {
        let Some(info) = self.engine().and_then(|e| e.torrents().into_iter().find(|t| t.hash == hash)) else { return false };
        if !is_complete(&info) {
            return false;
        }
        if let Some(e) = self.engine() {
            e.pause_torrent(hash);
        }
        let m = self.meta.entry(hash.to_string()).or_default();
        m.handoff_since = Some(unix_now());
        m.seed_rule_done = true;
        self.save_meta();
        applog::info(format!("Removed from the list: {} (finished; Midgar or Turks will file it and delete this copy)", info.name));
        true
    }

    /// Handed-off downloads nobody took within `HANDOFF_SECS` leave the list, files kept.
    fn expire_handoffs(&mut self) {
        let now = unix_now();
        let old: Vec<String> = self.meta.iter().filter(|(_, m)| m.handoff_since.is_some_and(|t| now.saturating_sub(t) > handoff_secs())).map(|(h, _)| h.clone()).collect();
        if old.is_empty() {
            return;
        }
        for h in &old {
            let name = self.engine().and_then(|e| e.torrents().into_iter().find(|t| &t.hash == h)).map(|t| t.name).unwrap_or_default();
            let delete = self.settings.unclaimed_hours > 0.0;
            if let Some(e) = self.engine() {
                e.remove_torrent(h, delete);
            }
            self.meta.remove(h);
            if !name.is_empty() {
                applog::warn(format!("Neither Midgar nor Turks took {name} within a day; removed it, files {}", if delete { "deleted" } else { "kept" }));
            }
        }
        self.save_meta();
    }

    /// With "Delete unclaimed after" on, a finished download that nobody took
    /// leaves the list with its files, so nothing piles up in the download folder.
    fn sweep_unclaimed(&mut self) {
        let hours = self.settings.unclaimed_hours;
        if hours <= 0.0 {
            return;
        }
        let dir = self.settings.download_dir.clone();
        let now = unix_now() as i64;
        let due: Vec<(String, String)> = match self.engine() {
            Some(e) => e
                .torrents()
                .into_iter()
                .filter(|t| unclaimed_due(t, self.meta.get(&t.hash).is_some_and(|m| m.handoff_since.is_some()), hours, &dir, now))
                .map(|t| (t.hash, t.name))
                .collect(),
            None => return,
        };
        if due.is_empty() {
            return;
        }
        for (h, name) in &due {
            if let Some(e) = self.engine() {
                e.remove_torrent(h, true);
            }
            self.meta.remove(h);
            applog::warn(format!("Neither Midgar nor Turks took {name} within {hours} h of finishing; removed it and deleted its files"));
        }
        self.save_meta();
    }

    fn seed_goal_met(&self, t: &TorrentInfo, ratio: f64) -> bool {
        goal_met(t.state, t.is_private, t.seeding_secs as i64, ratio, &self.settings)
    }

    fn refresh_snapshot(&mut self) {
        let Some(e) = self.engine.as_ref() else { return };
        let infos = e.torrents();
        let totals = e.totals();
        let (files, trackers) = match &self.watch_files {
            Some(h) => (e.files(h), e.trackers(h)),
            None => (Vec::new(), Vec::new()),
        };
        let mut views = Vec::with_capacity(infos.len());
        let (mut dl, mut ul) = (0i64, 0i64);
        // Is the network usable at all? If not, nothing counts as stalled.
        let (prev_dl, prev_ul) = self.snap.lock().map(|s| (s.dl_rate, s.ul_rate)).unwrap_or((0, 0));
        // LIFESTREAM_ASSUME_ONLINE=1 is for testing on a machine without internet.
        let assume_online = std::env::var("LIFESTREAM_ASSUME_ONLINE").is_ok_and(|v| v == "1");
        // Signs the network works: DHT contacts, any peer connected to anything, or traffic.
        let any_peers = infos.iter().any(|i| i.num_peers > 0);
        let net_ok = !self.kill_hold && !self.user_paused && (assume_online || totals.dht_nodes > 0 || any_peers || prev_dl > 0 || prev_ul > 0);
        let now = Instant::now();
        self.stall.retain(|h, _| infos.iter().any(|i| &i.hash == h));
        for info in infos {
            dl += info.dl_rate as i64;
            ul += info.ul_rate as i64;
            let base = info.all_time_download.max(info.total_done).max(1);
            let ratio = info.all_time_upload as f64 / base as f64;
            let left = (info.total_wanted - info.total_done).max(0);
            // No time left for paused downloads, and none from a trickle that would
            // take more than 100 days (a paused torrent can still report a few B/s).
            let eta = if info.state == 2 && !info.paused && info.dl_rate > 0 {
                Some(left / info.dl_rate as i64).filter(|s| *s <= 100 * 86_400)
            } else {
                None
            };
            let m = self.meta.get(&info.hash);
            let handoff = m.is_some_and(|m| m.handoff_since.is_some());
            let met = handoff || self.seed_goal_met(&info, ratio);
            let category = m.map(|m| m.category.clone()).unwrap_or_default();
            // A stopped torrent that's running again (e.g. via the web UI) isn't stopped.
            let stopped = info.paused && m.map(|m| m.stopped).unwrap_or(false);
            // A magnet that hasn't got its details yet has no size, so "left" is 0.
            let trying = !info.paused && (info.state == 1 || info.state == 2) && (left > 0 || !info.has_metadata);
            let mark = self.stall.entry(info.hash.clone()).or_insert((now, info.total_done));
            if !trying || !net_ok || info.total_done > mark.1 || info.dl_rate > 0 {
                *mark = (now, info.total_done);
            }
            let stalled_secs = now.duration_since(mark.0).as_secs() as i64;
            views.push(TorrentView { info, category, ratio, eta_secs: eta, seed_goal_met: met, stopped, stalled_secs, handoff });
        }
        views.sort_by_key(|v| (v.info.queue_position < 0, v.info.queue_position, v.info.added_time));
        self.apply_seed_rules(&views);
        // Handed-off downloads stay stopped (a restart resumes them), so Midgar sees them as done.
        let resumed: Vec<String> = views.iter().filter(|v| v.handoff && !(v.info.paused && !v.info.auto_managed)).map(|v| v.info.hash.clone()).collect();
        for h in &resumed {
            if let Some(e) = self.engine() {
                e.pause_torrent(h);
            }
        }
        self.expire_handoffs();
        self.sweep_unclaimed();

        if let Ok(mut s) = self.snap.lock() {
            s.started = self.started;
            s.torrents = views;
            s.dl_rate = dl;
            s.ul_rate = ul;
            s.files_hash = self.watch_files.clone();
            s.files = files;
            s.trackers = trackers;
            s.user_paused = self.user_paused;
            s.kill_hold = self.kill_hold;
            s.kill_reason = self.kill_reason.clone();
            s.adapter_ip = self.adapter_ip.clone();
            s.listen_port = totals.listen_port;
            s.external_port = totals.external_port;
            s.listen_error = totals.listen_error.clone();
            s.incoming_seen = self.incoming_seen;
            s.turtle_active = self.turtle_active;
            s.leak = self.leak.clone();
            s.leak_checking = self.leak_checking;
            s.rss_items = self.rss_items.clone();
            s.rss_status = self.rss_status.clone();
            s.rss_checking = self.rss_checking;
            s.blocklist_count = self.blocklist_count;
            s.blocklist_status = self.blocklist_status.clone();
            s.restart_needed = self.settings.pex != self.pex_at_start;
            s.toast = self.toast.clone();
            s.alert = self.alert.clone();
        }
    }

    fn set_awake(&self) {
        #[cfg(windows)]
        {
            let busy = self.settings.prevent_sleep
                && self.snap.lock().map(|s| s.torrents.iter().any(|t| t.info.state == 2 && !t.info.paused)).unwrap_or(false);
            crate::winint::keep_awake(busy);
        }
    }

    // ---------------------------------------------------------------- main loop

    fn run(mut self) {
        applog::info(format!("Lifestream {} starting.", env!("CARGO_PKG_VERSION")));
        self.evaluate_adapter();
        self.turtle_active = self.settings.turtle_manual || self.in_turtle_window();
        let lt = self.build_lt();
        let state_dir = crate::settings::engine_dir().display().to_string();
        let start_paused = self.kill_hold;
        match ffi::new_engine(&lt, self.settings.pex, &state_dir, start_paused) {
            Ok(e) => {
                self.engine = Some(e);
                self.applied = Some(lt);
                applog::info("Torrent engine started.");
            }
            Err(e) => {
                let msg = format!("The torrent engine couldn't start: {}", e.what());
                applog::error(&msg);
                if let Ok(mut s) = self.snap.lock() {
                    s.engine_error = Some(msg);
                }
            }
        }
        if self.kill_hold {
            applog::warn(format!("Kill switch: {}", self.kill_reason));
        }
        let cached = crate::blocklist::load_cached();
        if !cached.is_empty() {
            self.blocklist_count = cached.len();
            self.blocklist_status = format!("{} ranges loaded.", cached.len());
            if let Some(e) = self.engine() {
                e.set_ip_filter(&cached);
            }
        } else if !self.settings.blocklist_url.trim().is_empty() {
            self.update_blocklist();
        }
        self.sync_engine();

        let mut last_adapter = Instant::now();
        let mut last_slow = Instant::now() - Duration::from_secs(60);
        let mut last_resume_save = Instant::now();
        let mut last_incoming = Instant::now() - Duration::from_secs(60);
        let mut last_leak = Instant::now();
        loop {
            // Commands from the UI, briefly blocking so the loop isn't hot.
            match self.rx.recv_timeout(Duration::from_millis(250)) {
                Ok(cmd) => {
                    if !self.handle(cmd) {
                        break;
                    }
                    while let Ok(cmd) = self.rx.try_recv() {
                        if !self.handle(cmd) {
                            return self.shutdown();
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            while let Ok(bg) = self.bg_rx.try_recv() {
                self.handle_bg(bg);
            }
            let alerts = match self.engine() {
                Some(e) => e.pop_alerts(),
                None => Vec::new(),
            };
            for a in alerts {
                self.handle_alert(&a);
            }

            // The kill switch checks the adapter twice a second.
            if last_adapter.elapsed() >= Duration::from_millis(500) {
                last_adapter = Instant::now();
                self.evaluate_adapter();
                self.sync_engine();
            }
            self.refresh_snapshot();

            if last_slow.elapsed() >= Duration::from_secs(5) {
                last_slow = Instant::now();
                let turtle = self.settings.turtle_manual || self.in_turtle_window();
                if turtle != self.turtle_active {
                    self.turtle_active = turtle;
                    applog::info(if turtle { "Turtle mode on." } else { "Turtle mode off." });
                    self.sync_engine();
                }
                self.check_rss(false);
                self.set_awake();
                if self.settings.blocklist_auto
                    && !self.settings.blocklist_url.trim().is_empty()
                    && chrono::Utc::now().timestamp() - self.settings.blocklist_last_update > 7 * 86400
                    && self.blocklist_status != "Downloading…"
                {
                    self.update_blocklist();
                }
                if self.settings.auto_backup {
                    crate::backup::auto_backup_if_due(&mut self.settings);
                }
                if self.toast.as_ref().map(|t| t.1.elapsed() > Duration::from_secs(5)).unwrap_or(false) {
                    self.toast = None;
                }
            }
            // Keep the protection badge honest: re-check whenever the bound
            // address changes, and every 30 minutes otherwise.
            if self.settings.bind_only && !self.kill_hold && !self.leak_checking {
                let stale_ip = self.leak.as_ref().map(|l| l.bound_ip != self.adapter_ip).unwrap_or(true);
                if (stale_ip && last_leak.elapsed() >= Duration::from_secs(3))
                    || last_leak.elapsed() >= Duration::from_secs(30 * 60)
                {
                    last_leak = Instant::now();
                    self.leak_check();
                }
            }
            if last_incoming.elapsed() >= Duration::from_secs(15) {
                last_incoming = Instant::now();
                if !self.incoming_seen {
                    self.incoming_seen = self.engine.as_ref().map(|e| e.check_incoming()).unwrap_or(false);
                }
            }
            if last_resume_save.elapsed() >= Duration::from_secs(120) {
                last_resume_save = Instant::now();
                if let Some(e) = self.engine() {
                    e.request_resume_save(false);
                }
            }
        }
        self.shutdown();
    }

    fn shutdown(mut self) {
        applog::info("Saving progress and shutting down…");
        if let Some(e) = self.engine() {
            e.save_all_and_wait(5000);
        }
        self.engine = None;
        self.rss_history.save();
        self.save_meta();
        #[cfg(windows)]
        crate::winint::keep_awake(false);
    }
}

/// Shown in the UI before the user has a real list.
pub fn human_bytes(n: i64) -> String {
    let n = n.max(0) as f64;
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{} {}", v as i64, UNITS[i])
    } else if v >= 100.0 {
        format!("{:.0} {}", v, UNITS[i])
    } else {
        format!("{:.1} {}", v, UNITS[i])
    }
}

pub fn human_rate(n: i64) -> String {
    format!("{}/s", human_bytes(n))
}

pub fn human_eta(secs: i64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else if secs < 86400 {
        format!("{}h {}m", secs / 3600, (secs / 60) % 60)
    } else {
        format!("{}d {}h", secs / 86400, (secs / 3600) % 24)
    }
}

#[cfg(test)]
mod unclaimed_tests {
    use super::{unclaimed_due, TorrentInfo};
    fn done(dir: &str, finished: i64) -> TorrentInfo {
        TorrentInfo { has_metadata: true, total_wanted: 100, total_done: 100, save_path: dir.into(), completed_time: finished, ..Default::default() }
    }
    #[test]
    fn only_finished_unclaimed_downloads_in_the_main_folder_are_due() {
        let now = 1_000_000;
        let old = done("/volume1/data/torrents", now - 25 * 3600);
        assert!(unclaimed_due(&old, false, 24.0, "/volume1/data/torrents/", now));
        assert!(!unclaimed_due(&old, false, 0.0, "/volume1/data/torrents", now), "off by default");
        assert!(!unclaimed_due(&old, true, 24.0, "/volume1/data/torrents", now), "hand-offs have their own timer");
        assert!(!unclaimed_due(&done("/volume1/data/torrents", now - 3600), false, 24.0, "/volume1/data/torrents", now), "too recent");
        assert!(!unclaimed_due(&done("/volume1/ISOs", now - 99 * 3600), false, 24.0, "/volume1/data/torrents", now), "other folder");
        let mut part = old.clone();
        part.total_done = 50;
        assert!(!unclaimed_due(&part, false, 24.0, "/volume1/data/torrents", now), "unfinished");
        assert!(!unclaimed_due(&done("/volume1/data/torrents", 0), false, 24.0, "/volume1/data/torrents", now), "no finish time");
    }
}
