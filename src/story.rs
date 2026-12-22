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
    pub fn change_key(&self) -> (bool, bool, bool, bool, &str, u32, bool, bool, u16, bool) {
        (self.m, self.c, self.f, self.d, self.o.as_str(), self.cv, self.s, self.ad, self.sp, self.v.is_some())
    }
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
}

impl Hit {
    pub fn new(m: u64, p: [f32; 3], w: u32, dm: i32, k: u8, ms: bool) -> Hit {
        Hit { m, p, w, dm: dm.max(0), k, ms }
    }

    /// Relay payload with `"t": "h"`.
    pub fn value(&self) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or(Value::Null);
        value["t"] = json!("h");
        value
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
        };
        let value = state.value();
        assert_eq!(value["t"], "st");
        let back: StoryState = serde_json::from_value(value).unwrap();
        assert_eq!(back, state);
        assert!(back.from_host());
    }

    #[test]
    fn hit_round_trips_with_hex_model_key_and_clamped_damage() {
        let hit = Hit::new(0xDEAD_BEEF_CAFE_BABE, [1.0, 2.0, 3.0], 0x1B06_D571, -10, 0, true);
        assert_eq!(hit.dm, 0);
        let value = hit.value();
        assert_eq!(value["t"], "h");
        assert_eq!(value["m"], "DEADBEEFCAFEBABE");
        let back: Hit = serde_json::from_value(value).unwrap();
        assert_eq!(back, hit);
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
}
