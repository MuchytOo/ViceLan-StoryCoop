//! Story Co-op protocol payloads and state machines.
//!
//! Kept free of Win32 / ViceHook calls so cutscene detection, post-cutscene
//! rally logic, and stream-mode selection can all be tested offline.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::Config;

/// Maximum length of the synced mission objective line, matching ViceHook's
/// `hudObjective` limit (255 bytes minus safety margin).
pub const MAX_OBJECTIVE_CHARS: usize = 240;

/// Built-in GTA VI protagonist model keys (`player_story000_00` and `player_story000_01`).
pub const LEAD_0: u64 = 0x6B13_B6B4_3F95_9856;
pub const LEAD_1: u64 = 0xFBF1_DAE4_1545_B75D;

/// Returns the complementary protagonist model for auto Jason/Lucia co-op pairing.
pub fn partner_lead_model(host_model: u64) -> Option<u64> {
    match host_model {
        LEAD_0 => Some(LEAD_1),
        LEAD_1 => Some(LEAD_0),
        _ => None,
    }
}

/// The vehicle the host is currently driving, so clients know whether they can
/// rally straight into a passenger seat.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HostRide {
    #[serde(default, with = "crate::proto::u64hex")]
    pub m: u64,
    #[serde(default)]
    pub p: [f32; 3],
    #[serde(default)]
    pub h: f32,
    #[serde(default)]
    pub mp: i32,
    /// Bitmask of occupied passenger seats (`0..7`) on the host.
    #[serde(default)]
    pub occ: u8,
}

/// Authoritative story state broadcast from the host to all clients.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StoryState {
    #[serde(default)]
    pub r: String,
    /// Host is currently in an active story mission (`flow.running && !flow.ticking`).
    #[serde(default)]
    pub m: bool,
    /// Host is in a cutscene (auto-detected or manually forced).
    #[serde(default)]
    pub c: bool,
    /// Host's screen is currently faded out.
    #[serde(default)]
    pub f: bool,
    /// A scripted conversation / mission dialogue is playing on the host.
    #[serde(default)]
    pub d: bool,
    /// Current HUD objective line (empty when none).
    #[serde(default)]
    pub o: String,
    /// Host world position.
    #[serde(default)]
    pub p: [f32; 3],
    /// Host heading in radians.
    #[serde(default)]
    pub h: f32,
    /// Incremented on every cutscene start or end transition.
    #[serde(default)]
    pub cv: u32,
    /// Host's binary media stream server is up and accepting viewers.
    #[serde(default)]
    pub s: bool,
    /// TCP port of the host's binary media stream server.
    #[serde(default)]
    pub sp: u16,
    /// True when the host is streaming audio for active mission dialogue.
    #[serde(default)]
    pub ad: bool,
    /// Host's current vehicle, when driving or seated in one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v: Option<HostRide>,
    /// Host's active GPS map waypoint, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wp: Option<[f32; 3]>,
    /// Host's currently tuned car radio station hash (`0` when none).
    #[serde(default)]
    pub rs: u32,
    /// Host's player ped model key (for auto Jason/Lucia pairing).
    #[serde(default, with = "crate::proto::u64hex")]
    pub hm: u64,
    /// Host's currently held weapon hash (`0` when bare-handed).
    #[serde(default)]
    pub hw: u32,
    /// Host's total ammo count for `hw`.
    #[serde(default)]
    pub ha: i32,
    /// Monotonic sequence number for the latest mission/event cash payout.
    #[serde(default)]
    pub rew_seq: u32,
    /// Amount of the latest mission/event cash payout (`0` when none).
    #[serde(default)]
    pub rew_amt: i64,
}

impl StoryState {
    /// Relay payload with `"t": "st"`.
    pub fn value(&self) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or(Value::Null);
        value["t"] = json!("st");
        value
    }

    /// True if this packet came from the lobby host.
    pub fn from_host(&self) -> bool {
        self.r == "host"
    }

    /// Compact equality tuple used to push state changes immediately rather
    /// than waiting for the 250 ms heartbeat.
    pub fn change_key(&self) -> (bool, bool, bool, bool, &str, u32, bool, bool, u16, bool, bool, u32, u32) {
        (
            self.m,
            self.c,
            self.f,
            self.d,
            self.o.as_str(),
            self.cv,
            self.s,
            self.ad,
            self.sp,
            self.v.is_some(),
            self.wp.is_some(),
            self.rs,
            self.rew_seq,
        )
    }
}

fn default_no_tyre() -> i8 {
    -1
}

/// Co-op damage report sent by a client when one of its shots hits a replicated
/// host NPC so the host applies equivalent damage to the authoritative entity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Hit {
    /// Model key of the replicated entity the client shot.
    #[serde(default, with = "crate::proto::u64hex")]
    pub m: u64,
    /// Target entity's position on the client when hit.
    #[serde(default)]
    pub p: [f32; 3],
    /// Weapon hash used by the client.
    #[serde(default)]
    pub w: u32,
    /// Damage amount (>= 0).
    #[serde(default)]
    pub dm: i32,
    /// Entity kind (`entities::PED` or `entities::VEHICLE`).
    #[serde(default)]
    pub k: u8,
    /// True if the target was flagged as a mission entity.
    #[serde(default)]
    pub ms: bool,
    /// Burst wheel index (`0..=5`) for vehicle tyre sync, or `-1` when none.
    #[serde(default = "default_no_tyre")]
    pub ty: i8,
}

impl Hit {
    pub fn new(m: u64, p: [f32; 3], w: u32, dm: i32, k: u8, ms: bool) -> Hit {
        Hit { m, p, w, dm: dm.max(0), k, ms, ty: -1 }
    }

    pub fn with_tyre(mut self, tyre: i8) -> Hit {
        self.ty = tyre;
        self
    }

    /// Relay payload with `"t": "h"`.
    pub fn value(&self) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or(Value::Null);
        value["t"] = json!("h");
        value
    }
}

/// Ping marker categories.
pub const PING_POINT: u8 = 0;
pub const PING_ENEMY: u8 = 1;
pub const PING_VEHICLE: u8 = 2;

/// Tactical world ping broadcast to lobby teammates (`"t": "pg"`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Ping {
    #[serde(default)]
    pub t: String,
    #[serde(default)]
    pub n: String,
    #[serde(default)]
    pub p: [f32; 3],
    #[serde(default)]
    pub k: u8,
}

impl Ping {
    pub fn new(name: &str, p: [f32; 3], k: u8) -> Ping {
        Ping { t: "pg".into(), n: name.into(), p, k }
    }

    pub fn value(&self) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or(Value::Null);
        value["t"] = json!("pg");
        value
    }
}

/// Co-op revive signal sent when a teammate revives a downed player (`"t": "rv"`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Revive {
    #[serde(default)]
    pub t: String,
    #[serde(default)]
    pub n: String,
    #[serde(default)]
    pub target: String,
}

impl Revive {
    pub fn new(from_name: &str, target_uid: &str) -> Revive {
        Revive { t: "rv".into(), n: from_name.into(), target: target_uid.into() }
    }

    pub fn value(&self) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or(Value::Null);
        value["t"] = json!("rv");
        value
    }
}

/// Synced explosion event (`"t": "x"`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Boom {
    #[serde(default)]
    pub p: [f32; 3],
    #[serde(default)]
    pub ek: i32,
    #[serde(default)]
    pub sc: f32,
}

impl Boom {
    pub fn new(p: [f32; 3], ek: i32, sc: f32) -> Boom {
        Boom { p, ek, sc: sc.clamp(0.2, 4.0) }
    }

    pub fn value(&self) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or(Value::Null);
        value["t"] = json!("x");
        value
    }
}

/// Bleedout window before a downed player dies normally.
pub const BLEEDOUT_SECS: u64 = 30;
/// Post-revive damage grace period so the revived player isn't instantly downed again.
pub const REVIVE_IMMUNITY: Duration = Duration::from_secs(4);

/// Outcome of one [`DownedState::step`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownedTick {
    Clear,
    Active(u64),
    TimedOut,
}

/// Pure-Rust bleedout/revive state machine for Story Co-op downed teammates.
#[derive(Debug, Default)]
pub struct DownedState {
    until: Option<Instant>,
    immune_until: Option<Instant>,
    last_revived_by: Option<String>,
}

impl DownedState {
    pub fn new() -> DownedState {
        DownedState::default()
    }

    pub fn is_downed(&self) -> bool {
        self.until.is_some()
    }

    pub fn can_enter(&self, now: Instant) -> bool {
        self.until.is_none() && self.immune_until.is_none_or(|t| now >= t)
    }

    pub fn enter(&mut self, now: Instant) {
        self.until = Some(now + Duration::from_secs(BLEEDOUT_SECS));
        self.last_revived_by = None;
    }

    pub fn receive_revive(&mut self, by_name: &str, now: Instant) -> bool {
        if self.until.take().is_some() {
            self.immune_until = Some(now + REVIVE_IMMUNITY);
            self.last_revived_by = Some(by_name.to_string());
            true
        } else {
            false
        }
    }

    pub fn give_up(&mut self, now: Instant) {
        self.until = None;
        self.immune_until = Some(now + REVIVE_IMMUNITY);
    }

    pub fn reset(&mut self) {
        self.until = None;
        self.immune_until = None;
        self.last_revived_by = None;
    }

    pub fn step(&mut self, now: Instant) -> DownedTick {
        let Some(until) = self.until else {
            return DownedTick::Clear;
        };
        if now >= until {
            self.until = None;
            self.immune_until = Some(now + REVIVE_IMMUNITY);
            DownedTick::TimedOut
        } else {
            DownedTick::Active(until.saturating_duration_since(now).as_secs().max(1))
        }
    }
}

/// Tracks increases in the host's wallet so clients receive matching co-op cash rewards.
#[derive(Debug, Default)]
pub struct CashTracker {
    last_wallet: Option<i64>,
    seq: u32,
    amount: i64,
    hold_until: Option<Instant>,
}

const REWARD_HOLD: Duration = Duration::from_secs(6);
const MAX_SINGLE_REWARD: i64 = 5_000_000;

impl CashTracker {
    pub fn new() -> CashTracker {
        CashTracker::default()
    }

    pub fn reset(&mut self) {
        *self = CashTracker::default();
    }

    pub fn observe(&mut self, wallet: i64, now: Instant) -> Option<(u32, i64)> {
        if let Some(until) = self.hold_until
            && now >= until
        {
            self.hold_until = None;
            self.amount = 0;
        }
        if wallet < 0 {
            return None;
        }
        let Some(prev) = self.last_wallet else {
            self.last_wallet = Some(wallet);
            return None;
        };
        self.last_wallet = Some(wallet);
        let delta = wallet.saturating_sub(prev);
        if delta > 0 {
            let clamped = delta.min(MAX_SINGLE_REWARD);
            self.seq = self.seq.wrapping_add(1).max(1);
            self.amount = clamped;
            self.hold_until = Some(now + REWARD_HOLD);
            Some((self.seq, clamped))
        } else {
            None
        }
    }

    pub fn current(&self, now: Instant) -> (u32, i64) {
        if self.hold_until.is_some_and(|u| now < u) && self.amount > 0 {
            (self.seq, self.amount)
        } else {
            (self.seq, 0)
        }
    }
}

/// Output of [`CutsceneDetector::update`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CutsceneReading {
    pub active: bool,
    pub seq: u32,
    pub changed: bool,
}

/// Hysteresis filter over camera, fade, anim-scene, and manual cutscene signals
/// so brief camera cuts or 1-frame fades do not flicker the client overlay.
#[derive(Debug)]
pub struct CutsceneDetector {
    enter_cinematic: Duration,
    enter_fade: Duration,
    exit_hold: Duration,
    active: bool,
    seq: u32,
    cinematic_since: Option<Instant>,
    fade_since: Option<Instant>,
    clear_since: Option<Instant>,
}

impl Default for CutsceneDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl CutsceneDetector {
    pub fn new() -> CutsceneDetector {
        CutsceneDetector {
            enter_cinematic: Duration::from_millis(250),
            enter_fade: Duration::from_millis(400),
            exit_hold: Duration::from_millis(600),
            active: false,
            seq: 0,
            cinematic_since: None,
            fade_since: None,
            clear_since: None,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn seq(&self) -> u32 {
        self.seq
    }

    pub fn update(
        &mut self,
        cinematic_cam: bool,
        screen_faded: bool,
        anim_scene: bool,
        manual: bool,
        now: Instant,
    ) -> CutsceneReading {
        let was_active = self.active;
        if manual {
            self.active = true;
            self.clear_since = None;
            if cinematic_cam || anim_scene {
                self.cinematic_since.get_or_insert(now);
            } else {
                self.cinematic_since = None;
            }
            if screen_faded {
                self.fade_since.get_or_insert(now);
            } else {
                self.fade_since = None;
            }
        } else {
            let cine = cinematic_cam || anim_scene;
            if cine {
                self.cinematic_since.get_or_insert(now);
            } else {
                self.cinematic_since = None;
            }
            if screen_faded {
                self.fade_since.get_or_insert(now);
            } else {
                self.fade_since = None;
            }

            if !self.active {
                let cine_ready = self
                    .cinematic_since
                    .is_some_and(|t| now.saturating_duration_since(t) >= self.enter_cinematic);
                let fade_ready = self
                    .fade_since
                    .is_some_and(|t| now.saturating_duration_since(t) >= self.enter_fade);
                if cine_ready || fade_ready {
                    self.active = true;
                    self.clear_since = None;
                }
            } else if cine || screen_faded {
                self.clear_since = None;
            } else {
                let clear_at = *self.clear_since.get_or_insert(now);
                if now.saturating_duration_since(clear_at) >= self.exit_hold {
                    self.active = false;
                    self.clear_since = None;
                }
            }
        }

        let changed = self.active != was_active;
        if changed {
            self.seq = self.seq.wrapping_add(1);
        }
        CutsceneReading { active: self.active, seq: self.seq, changed }
    }
}

/// Action suggested by [`RallyTracker`] to bring the client back to the host.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RallyTarget {
    BoardHostVehicle,
    Teleport([f32; 3], f32),
}

/// Tracks cutscene endings, mission starts, checkpoint fades, and host teleports
/// so the client automatically rallies next to the host (or into a passenger seat)
/// without spamming teleports.
#[derive(Debug, Default)]
pub struct RallyTracker {
    initialized: bool,
    last_in_cutscene: bool,
    last_seq: u32,
    last_in_mission: bool,
    last_faded: bool,
    last_host_pos: [f32; 3],
    last_rally_at: Option<Instant>,
}

const RALLY_COOLDOWN: Duration = Duration::from_secs(3);
const CUTSCENE_RALLY_DISTANCE: f32 = 8.0;
const MISSION_RALLY_DISTANCE: f32 = 40.0;
const FADE_RALLY_DISTANCE: f32 = 10.0;
const HOST_TELEPORT_DISTANCE: f32 = 45.0;
const TELEPORT_CLIENT_DISTANCE: f32 = 15.0;

impl RallyTracker {
    pub fn new() -> RallyTracker {
        RallyTracker::default()
    }

    pub fn reset(&mut self) {
        *self = RallyTracker::default();
    }

    pub fn check(
        &mut self,
        state: &StoryState,
        client_pos: [f32; 3],
        auto_rally: bool,
        now: Instant,
    ) -> Option<RallyTarget> {
        if !self.initialized {
            self.initialized = true;
            self.last_in_cutscene = state.c;
            self.last_seq = state.cv;
            self.last_in_mission = state.m;
            self.last_faded = state.f;
            self.last_host_pos = state.p;
            return None;
        }

        let cutscene_ended = self.last_in_cutscene && !state.c && state.cv != self.last_seq;
        let mission_started = !self.last_in_mission && state.m;
        let fade_ended = self.last_faded && !state.f;
        let host_teleported = self.last_host_pos != [0.0; 3]
            && flat_or_3d_distance(self.last_host_pos, state.p) > HOST_TELEPORT_DISTANCE;

        self.last_in_cutscene = state.c;
        self.last_seq = state.cv;
        self.last_in_mission = state.m;
        self.last_faded = state.f;
        self.last_host_pos = state.p;

        if !auto_rally || state.c || state.f {
            return None;
        }
        if let Some(last) = self.last_rally_at
            && now.saturating_duration_since(last) < RALLY_COOLDOWN
        {
            return None;
        }

        let dist = flat_or_3d_distance(client_pos, state.p);
        let should_rally = (cutscene_ended && (state.v.is_some() || dist > CUTSCENE_RALLY_DISTANCE))
            || (mission_started && dist > MISSION_RALLY_DISTANCE)
            || (fade_ended && (state.v.is_some() || dist > FADE_RALLY_DISTANCE))
            || (host_teleported && (state.v.is_some() || dist > TELEPORT_CLIENT_DISTANCE));
        if !should_rally {
            return None;
        }

        self.last_rally_at = Some(now);
        if state.v.is_some() {
            Some(RallyTarget::BoardHostVehicle)
        } else {
            Some(RallyTarget::Teleport(safe_rally_pos(state.p, state.h), state.h))
        }
    }
}

/// Picks the first passenger seat free on both the host (`host_occ` bitmask)
/// and the local client (`local_free`), falling back to the first locally free seat.
pub fn first_free_shared_seat(
    host_occ: u8,
    max_passengers: i32,
    local_free: impl Fn(i32) -> bool,
) -> Option<i32> {
    let limit = max_passengers.clamp(1, 8);
    for seat in 0..limit {
        if (host_occ & (1 << seat)) == 0 && local_free(seat) {
            return Some(seat);
        }
    }
    (0..limit).find(|&seat| local_free(seat))
}

/// Computes a safe spawn/rally point 1.8 m to the right of the host using GTA's
/// heading convention (`forward = [-sin(h), cos(h)]`, `right = [cos(h), sin(h)]`).
pub fn safe_rally_pos(host_p: [f32; 3], host_h: f32) -> [f32; 3] {
    [host_p[0] + host_h.cos() * 1.8, host_p[1] + host_h.sin() * 1.8, host_p[2]]
}

fn flat_or_3d_distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    let (dx, dy, dz) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// Current host media streaming mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum StreamMode {
    #[default]
    Off = 0,
    CutsceneVideoAudio = 1,
    DialogueAudioOnly = 2,
}

impl StreamMode {
    pub fn from_u8(v: u8) -> StreamMode {
        match v {
            1 => StreamMode::CutsceneVideoAudio,
            2 => StreamMode::DialogueAudioOnly,
            _ => StreamMode::Off,
        }
    }
}

/// Decides what media the host should capture and transmit right now.
pub fn desired_stream_mode(cfg: &Config, state: &StoryState) -> StreamMode {
    if !cfg.story_coop {
        return StreamMode::Off;
    }
    if state.c && cfg.stream_cutscenes {
        StreamMode::CutsceneVideoAudio
    } else if state.m && state.d && cfg.stream_dialogue_audio {
        StreamMode::DialogueAudioOnly
    } else {
        StreamMode::Off
    }
}

/// Truncates UTF-8 objective text cleanly to at most `max_chars` characters.
pub fn clip_objective(text: &str) -> String {
    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
    let trimmed = clean.trim();
    if trimmed.chars().count() <= MAX_OBJECTIVE_CHARS {
        trimmed.to_string()
    } else {
        trimmed.chars().take(MAX_OBJECTIVE_CHARS).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn story_state_round_trips_and_sets_packet_kind() {
        let state = StoryState {
            r: "host".into(),
            m: true,
            c: true,
            f: false,
            d: true,
            o: "Go to the diner".into(),
            p: [10.0, 20.0, 3.5],
            h: 1.2,
            cv: 4,
            s: true,
            sp: 7778,
            ad: false,
            v: Some(HostRide { m: 0x1234_5678_9ABC_DEF0, p: [10.0, 20.0, 3.0], h: 0.5, mp: 3, occ: 0b01 }),
            wp: Some([50.0, 60.0, 4.0]),
            rs: 0x55AA_1122,
            hm: LEAD_0,
            hw: 0x1B06_D571,
            ha: 90,
            rew_seq: 7,
            rew_amt: 2500,
        };
        let value = state.value();
        assert_eq!(value["t"], "st");
        let back: StoryState = serde_json::from_value(value).unwrap();
        assert_eq!(back, state);
        assert!(back.from_host());
    }

    #[test]
    fn hit_round_trips_with_hex_model_key_and_clamped_damage() {
        let hit = Hit::new(0xDEAD_BEEF_CAFE_BABE, [1.0, 2.0, 3.0], 0x1B06_D571, -10, 0, true).with_tyre(2);
        assert_eq!(hit.dm, 0);
        assert_eq!(hit.ty, 2);
        let value = hit.value();
        assert_eq!(value["t"], "h");
        assert_eq!(value["m"], "DEADBEEFCAFEBABE");
        let back: Hit = serde_json::from_value(value).unwrap();
        assert_eq!(back, hit);
        let legacy: Hit = serde_json::from_str(r#"{"m":"0000000000000001","p":[0,0,0]}"#).unwrap();
        assert_eq!(legacy.ty, -1);
    }

    #[test]
    fn cutscene_detector_applies_hysteresis_and_manual_override() {
        let t0 = Instant::now();
        let mut det = CutsceneDetector::new();

        // Single-frame flicker does not trigger cutscene mode.
        let r = det.update(true, false, false, false, t0);
        assert!(!r.active && !r.changed && r.seq == 0);
        let r = det.update(false, false, false, false, t0 + Duration::from_millis(100));
        assert!(!r.active && !r.changed && r.seq == 0);

        // Sustained cinematic camera >= 250 ms enters cutscene mode.
        assert!(!det.update(true, false, false, false, t0 + Duration::from_millis(200)).active);
        let r = det.update(true, false, false, false, t0 + Duration::from_millis(450));
        assert!(r.active && r.changed && r.seq == 1);

        // Dropping for < 600 ms stays active (no flicker between shots).
        let r = det.update(false, false, false, false, t0 + Duration::from_millis(600));
        assert!(r.active && !r.changed && r.seq == 1);
        let r = det.update(false, false, false, false, t0 + Duration::from_millis(1100));
        assert!(r.active && !r.changed && r.seq == 1);
        let r = det.update(false, false, false, false, t0 + Duration::from_millis(1210));
        assert!(!r.active && r.changed && r.seq == 2);

        // Screen fade needs 400 ms.
        assert!(!det.update(false, true, false, false, t0 + Duration::from_millis(2000)).active);
        assert!(!det.update(false, true, false, false, t0 + Duration::from_millis(2390)).active);
        let r = det.update(false, true, false, false, t0 + Duration::from_millis(2400));
        assert!(r.active && r.changed && r.seq == 3);

        // Manual override activates immediately without waiting.
        let mut det2 = CutsceneDetector::new();
        let r = det2.update(false, false, false, true, t0);
        assert!(r.active && r.changed && r.seq == 1);
        let r = det2.update(false, false, false, false, t0 + Duration::from_millis(650));
        assert!(r.active && !r.changed);
        let r = det2.update(false, false, false, false, t0 + Duration::from_millis(1300));
        assert!(!r.active && r.changed && r.seq == 2);
    }

    #[test]
    fn rally_tracker_teleports_boards_vehicle_and_respects_cooldown() {
        let t0 = Instant::now();
        let mut tracker = RallyTracker::new();
        let mut state = StoryState { r: "host".into(), m: false, c: true, cv: 1, p: [100.0, 200.0, 5.0], h: 0.0, ..StoryState::default() };

        // First sample initializes state without teleporting.
        assert_eq!(tracker.check(&state, [0.0, 0.0, 0.0], true, t0), None);

        // Cutscene ends on foot far from host -> Teleport to safe offset.
        state.c = false;
        state.cv = 2;
        let target = tracker.check(&state, [0.0, 0.0, 0.0], true, t0 + Duration::from_secs(1));
        assert_eq!(target, Some(RallyTarget::Teleport([101.8, 200.0, 5.0], 0.0)));

        // Cooldown prevents an immediate second rally.
        state.c = true;
        state.cv = 3;
        assert_eq!(tracker.check(&state, [0.0, 0.0, 0.0], true, t0 + Duration::from_secs(2)), None);
        state.c = false;
        state.cv = 4;
        state.v = Some(HostRide { m: 1, p: state.p, h: 0.0, mp: 3, occ: 0 });
        assert_eq!(tracker.check(&state, [0.0, 0.0, 0.0], true, t0 + Duration::from_secs(2)), None);

        // After cooldown, mission start far away while host is in a car -> BoardHostVehicle.
        state.m = true;
        assert_eq!(
            tracker.check(&state, [0.0, 0.0, 0.0], true, t0 + Duration::from_secs(5)),
            Some(RallyTarget::BoardHostVehicle)
        );
    }

    #[test]
    fn shared_seat_skips_host_occupied_story_npc_seats() {
        // Seat 0 occupied by a story NPC on host -> pick seat 1.
        assert_eq!(first_free_shared_seat(0b0001, 3, |_| true), Some(1));
        // Seats 0 and 1 occupied on host, seat 2 busy locally -> fallback to locally free seat 0.
        assert_eq!(first_free_shared_seat(0b0011, 3, |s| s == 0), Some(0));
        // No seats free locally -> None.
        assert_eq!(first_free_shared_seat(0b0000, 3, |_| false), None);
    }

    #[test]
    fn rally_tracker_handles_checkpoint_fade_and_host_teleport() {
        let t0 = Instant::now();
        let mut tracker = RallyTracker::new();
        let mut state = StoryState {
            r: "host".into(),
            m: true,
            f: true,
            p: [10.0, 10.0, 2.0],
            h: 0.0,
            ..StoryState::default()
        };
        assert_eq!(tracker.check(&state, [10.0, 10.0, 2.0], true, t0), None);

        // Checkpoint fade ends while client is > 10 m away.
        state.f = false;
        assert_eq!(
            tracker.check(&state, [25.0, 10.0, 2.0], true, t0 + Duration::from_secs(1)),
            Some(RallyTarget::Teleport([11.8, 10.0, 2.0], 0.0))
        );

        // Host teleports > 45 m (e.g. entering an interior) after cooldown.
        state.p = [200.0, 10.0, 2.0];
        assert_eq!(
            tracker.check(&state, [12.0, 10.0, 2.0], true, t0 + Duration::from_secs(5)),
            Some(RallyTarget::Teleport([201.8, 10.0, 2.0], 0.0))
        );
    }

    #[test]
    fn desired_stream_mode_follows_config_and_state() {
        let mut cfg = Config::default();
        let mut state = StoryState::default();
        assert_eq!(desired_stream_mode(&cfg, &state), StreamMode::Off);

        state.m = true;
        state.d = true;
        assert_eq!(desired_stream_mode(&cfg, &state), StreamMode::DialogueAudioOnly);

        cfg.stream_dialogue_audio = false;
        assert_eq!(desired_stream_mode(&cfg, &state), StreamMode::Off);

        state.c = true;
        assert_eq!(desired_stream_mode(&cfg, &state), StreamMode::CutsceneVideoAudio);

        cfg.stream_cutscenes = false;
        assert_eq!(desired_stream_mode(&cfg, &state), StreamMode::Off);

        cfg.stream_cutscenes = true;
        cfg.story_coop = false;
        assert_eq!(desired_stream_mode(&cfg, &state), StreamMode::Off);
    }

    #[test]
    fn partner_downed_cash_and_coop_event_packets_work() {
        assert_eq!(partner_lead_model(LEAD_0), Some(LEAD_1));
        assert_eq!(partner_lead_model(LEAD_1), Some(LEAD_0));
        assert_eq!(partner_lead_model(0x1234), None);

        let t0 = Instant::now();
        let mut downed = DownedState::new();
        assert!(downed.can_enter(t0));
        downed.enter(t0);
        assert!(downed.is_downed());
        assert_eq!(downed.step(t0 + Duration::from_secs(10)), DownedTick::Active(20));
        assert!(downed.receive_revive("Lucia", t0 + Duration::from_secs(12)));
        assert!(!downed.is_downed());
        assert!(!downed.can_enter(t0 + Duration::from_secs(13)));
        assert!(downed.can_enter(t0 + Duration::from_secs(17)));
        downed.enter(t0 + Duration::from_secs(20));
        assert_eq!(downed.step(t0 + Duration::from_secs(51)), DownedTick::TimedOut);

        let mut cash = CashTracker::new();
        assert_eq!(cash.observe(1000, t0), None);
        assert_eq!(cash.observe(800, t0 + Duration::from_secs(1)), None);
        assert_eq!(cash.observe(3300, t0 + Duration::from_secs(2)), Some((1, 2500)));
        assert_eq!(cash.current(t0 + Duration::from_secs(4)), (1, 2500));
        assert_eq!(cash.current(t0 + Duration::from_secs(9)), (1, 0));

        let pg = Ping::new("Jason", [1.0, 2.0, 3.0], PING_ENEMY);
        assert_eq!(serde_json::from_value::<Ping>(pg.value()).unwrap(), pg);
        let rv = Revive::new("Lucia", "peer-1");
        assert_eq!(serde_json::from_value::<Revive>(rv.value()).unwrap(), rv);
        let bm = Boom::new([4.0, 5.0, 6.0], 2, 10.0);
        assert_eq!(bm.sc, 4.0);
        let bv = bm.value();
        assert_eq!(bv["t"], "x");
        assert_eq!(serde_json::from_value::<Boom>(bv).unwrap(), bm);
    }
}
