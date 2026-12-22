//! The world's entities as the host sees them, and the puppets a client draws
//! for them.
//!
//! There are no ids on the wire: an entity reference means nothing in another
//! game, and the pool hands a freed slot to whatever is created next.  So a
//! client matches every snapshot entry to the puppet nearest to it, of the
//! same model, which is what keeps a car bound to its puppet while it drives
//! instead of respawning a new one four times a second (see [`Tracker`]).

use serde::{Deserialize, Serialize};

/// A pedestrian.
pub const PED: u8 = 0;
/// A vehicle.
pub const VEHICLE: u8 = 1;
/// A mission object / prop.
pub const OBJECT: u8 = 2;

/// Entity disposition for Story Co-op map blips.
pub const DISP_NEUTRAL: u8 = 0;
pub const DISP_HOSTILE: u8 = 1;
pub const DISP_FRIENDLY: u8 = 2;

/// Compact entity state bitflags sent alongside [`Seen`].
pub const FL_DEAD: u8 = 1 << 0;
pub const FL_SHOOTING: u8 = 1 << 1;
pub const FL_HAS_DRIVER: u8 = 1 << 2;
pub const FL_SIREN: u8 = 1 << 3;
pub const FL_ON_FIRE: u8 = 1 << 4;
pub const FL_RAGDOLL: u8 = 1 << 5;

/// One entity of the host's world, as it goes on the wire.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    /// The model key, as `GET_ENTITY_MODEL` returns it.  Hex text on the wire:
    /// see [`crate::proto::u64hex`] for why a number would not do.
    #[serde(with = "crate::proto::u64hex")]
    pub m: u64,
    /// Its own origin: a ped's feet, a vehicle's ground contact.
    pub p: [f32; 3],
    /// Heading, radians.
    pub h: f32,
    /// [`PED`] or [`VEHICLE`].
    #[serde(default)]
    pub k: u8,
    /// The gun a ped has in hand (`GET_CURRENT_PED_WEAPON`); `0` for a vehicle,
    /// or for a ped with nothing in its hands.
    #[serde(default)]
    pub w: u32,
    /// Health, so a copy of the host's ped is hurt and dies where the host's
    /// does; `0` for a vehicle.
    #[serde(default)]
    pub hp: i32,
    /// True if owned by a story script / mission (`IS_ENTITY_A_MISSION_ENTITY`
    /// or population type 7).
    #[serde(default)]
    pub ms: bool,
    /// Disposition: [`DISP_NEUTRAL`], [`DISP_HOSTILE`], or [`DISP_FRIENDLY`].
    #[serde(default)]
    pub hd: u8,
    /// Bitflags (`FL_*`) for death, gunfire, driver presence, siren, fire, and ragdoll.
    #[serde(default)]
    pub fl: u8,
    /// Vehicle engine health (`-100..=1000`, defaults to `1000` for healthy/legacy vehicles; `0` when ped/object).
    #[serde(default = "default_engine_health")]
    pub eh: i16,
    /// Vehicle/object 3D rotation (pitch, roll, yaw in degrees).
    #[serde(default)]
    pub rot: [f32; 3],
    /// Model key of a vehicle's driver (`0` when empty or ped/object).
    #[serde(default, with = "crate::proto::u64hex")]
    pub dm: u64,
    /// Burst tyres bitmask (wheels `0..6`).
    #[serde(default)]
    pub ty: u8,
    /// Fully open doors bitmask (doors `0..6`).
    #[serde(default)]
    pub dr: u8,
    /// Broken/detached doors bitmask (doors `0..6`).
    #[serde(default)]
    pub db: u8,
}

fn default_engine_health() -> i16 {
    1000
}

impl Seen {
    pub fn ped(m: u64, p: [f32; 3], h: f32) -> Seen {
        Seen {
            m,
            p,
            h,
            k: PED,
            w: 0,
            hp: 0,
            ms: false,
            hd: DISP_NEUTRAL,
            fl: 0,
            eh: 0,
            rot: [0.0; 3],
            dm: 0,
            ty: 0,
            dr: 0,
            db: 0,
        }
    }

    pub fn vehicle(m: u64, p: [f32; 3], h: f32) -> Seen {
        Seen {
            m,
            p,
            h,
            k: VEHICLE,
            w: 0,
            hp: 0,
            ms: false,
            hd: DISP_NEUTRAL,
            fl: 0,
            eh: 1000,
            rot: [0.0; 3],
            dm: 0,
            ty: 0,
            dr: 0,
            db: 0,
        }
    }

    pub fn object(m: u64, p: [f32; 3], h: f32, rot: [f32; 3]) -> Seen {
        Seen {
            m,
            p,
            h,
            k: OBJECT,
            w: 0,
            hp: 0,
            ms: true,
            hd: DISP_NEUTRAL,
            fl: 0,
            eh: 0,
            rot,
            dm: 0,
            ty: 0,
            dr: 0,
            db: 0,
        }
    }

    /// A ped that carries `w` and has `hp` health.
    pub fn armed(mut self, w: u32, hp: i32) -> Seen {
        self.w = w;
        self.hp = hp;
        self
    }

    /// Marks whether this entity belongs to a mission and its combat disposition.
    pub fn mission(mut self, is_mission: bool, disp: u8) -> Seen {
        self.ms = is_mission;
        self.hd = disp;
        self
    }

    /// The model the puppet needs in memory.
    pub fn model(&self) -> u64 {
        self.m
    }
}

/// Maximum number of mission objects kept so props never starve combat NPCs/vehicles.
const MAX_MISSION_OBJECTS: usize = 8;

/// Orders entities so mission NPCs/vehicles come first, then up to 8 mission
/// objects, then ambient traffic/peds by distance from `origin`, truncated to `max`.
pub fn prioritize(list: &mut Vec<Seen>, origin: [f32; 3], max: usize) {
    list.sort_by(|a, b| {
        let rank = |s: &Seen| -> u8 {
            if s.ms && s.k != OBJECT {
                0
            } else if s.ms && s.k == OBJECT {
                1
            } else {
                2
            }
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| apart(origin, a.p).total_cmp(&apart(origin, b.p)))
    });
    let mut objs = 0usize;
    list.retain(|s| {
        if s.k == OBJECT {
            if objs >= MAX_MISSION_OBJECTS {
                return false;
            }
            objs += 1;
        }
        true
    });
    list.truncate(max);
}

/// How far a pedestrian snapshot entry may be from the puppet it claims, in metres.
pub const MATCH_RANGE: f32 = 14.0;
/// How far a fast-moving vehicle snapshot entry may be from its puppet, in metres.
pub const MATCH_RANGE_VEHICLE: f32 = 36.0;

/// How many packets an entity may be missing before its puppet is deleted.
pub const MISSES: u8 = 3;

/// A puppet currently drawn, and the last snapshot entry it was matched to.
#[derive(Debug, Clone, Copy)]
pub struct Slot {
    pub seen: Seen,
    pub missed: u8,
}

/// What the caller must do with its puppets after one snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Nothing is drawn for this slot yet: spawn it.
    Born(usize),
    /// It was seen again: move the puppet to it.
    Moved(usize),
    /// The host has not had it for [`MISSES`] packets: delete the puppet.
    Died(usize),
}

/// Matches snapshots to the puppets already drawn.  Slot indices are stable
/// for the life of a puppet, so the caller can keep its own entities in a map
/// keyed by them.
#[derive(Debug, Default)]
pub struct Tracker {
    slots: Vec<Option<Slot>>,
}

impl Tracker {
    pub fn new() -> Tracker {
        Tracker::default()
    }

    /// What is drawn for one slot.
    pub fn slot(&self, at: usize) -> Option<Slot> {
        self.slots.get(at).copied().flatten()
    }

    /// How many puppets are live.
    pub fn len(&self) -> usize {
        self.slots.iter().filter(|s| s.is_some()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Forgets everything, saying which slots the caller must delete.
    pub fn clear(&mut self) -> Vec<Change> {
        let mut changes = Vec::new();
        for at in 0..self.slots.len() {
            if self.slots[at].take().is_some() {
                changes.push(Change::Died(at));
            }
        }
        changes
    }

    /// One snapshot from the host: what to spawn, move and delete.
    pub fn step(&mut self, list: &[Seen]) -> Vec<Change> {
        let mut changes = Vec::new();
        let mut claimed = vec![false; self.slots.len()];
        for want in list {
            let range = if want.k == VEHICLE { MATCH_RANGE_VEHICLE } else { MATCH_RANGE };
            let mut best: Option<(usize, bool, f32)> = None;
            for (at, slot) in self.slots.iter().enumerate() {
                let Some(slot) = slot else { continue };
                if claimed[at] || slot.seen.k != want.k || slot.seen.m != want.m {
                    continue;
                }
                let d = apart(slot.seen.p, want.p);
                if d > range {
                    continue;
                }
                let ms_match = slot.seen.ms == want.ms;
                let better = match best {
                    None => true,
                    Some((_, best_ms, best_d)) => (ms_match && !best_ms) || (ms_match == best_ms && d < best_d),
                };
                if better {
                    best = Some((at, ms_match, d));
                }
            }
            match best {
                Some((at, _, _)) => {
                    claimed[at] = true;
                    if let Some(slot) = self.slots[at].as_mut() {
                        slot.seen = *want;
                        slot.missed = 0;
                    }
                    changes.push(Change::Moved(at));
                }
                None => {
                    let at = self.free();
                    self.slots[at] = Some(Slot { seen: *want, missed: 0 });
                    claimed.push(true);
                    changes.push(Change::Born(at));
                }
            }
        }
        for at in 0..self.slots.len() {
            let Some(slot) = self.slots[at].as_mut() else { continue };
            if claimed.get(at).copied().unwrap_or(false) {
                continue;
            }
            slot.missed += 1;
            if slot.missed >= MISSES {
                self.slots[at] = None;
                changes.push(Change::Died(at));
            }
        }
        changes
    }

    /// The first free slot, reusing the holes a deleted puppet left behind.
    fn free(&mut self) -> usize {
        if let Some(at) = self.slots.iter().position(Option::is_none) {
            return at;
        }
        self.slots.push(None);
        self.slots.len() - 1
    }
}

/// How far apart two positions are, in metres.
fn apart(a: [f32; 3], b: [f32; 3]) -> f32 {
    let (dx, dy, dz) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_world_model_key_crosses_the_relay_as_text() {
        let car = Seen::vehicle(0xAB82_B7E1_69E2_2800, [1.0, 2.0, 3.0], 0.5);
        let text = serde_json::to_string(&car).unwrap();
        assert!(text.contains("\"m\":\"AB82B7E169E22800\""), "{text}");
        let back: Seen = serde_json::from_str(&text).unwrap();
        assert_eq!(back, car);
    }

    const CAR: u64 = 0xCA_0001;
    const OTHER_CAR: u64 = 0xCA_0002;
    const MAN: u64 = 0xAA_0001;

    #[test]
    fn a_car_keeps_its_puppet_while_it_drives() {
        let mut t = Tracker::new();
        assert_eq!(t.step(&[Seen::vehicle(CAR, [0.0, 0.0, 0.0], 0.0)]), vec![Change::Born(0)]);
        // A packet later it has moved three metres: the same puppet follows it.
        assert_eq!(t.step(&[Seen::vehicle(CAR, [3.0, 0.0, 0.0], 0.2)]), vec![Change::Moved(0)]);
        assert_eq!(t.len(), 1);
        assert_eq!(t.slot(0).unwrap().seen.p, [3.0, 0.0, 0.0]);
    }

    #[test]
    fn two_cars_are_two_puppets_and_the_nearer_one_wins() {
        let mut t = Tracker::new();
        let born = t.step(&[
            Seen::vehicle(CAR, [0.0, 0.0, 0.0], 0.0),
            Seen::vehicle(CAR, [40.0, 0.0, 0.0], 0.0),
        ]);
        assert_eq!(born, vec![Change::Born(0), Change::Born(1)]);
        // Swapped in the packet, still matched by where they are.
        let moved = t.step(&[
            Seen::vehicle(CAR, [40.5, 0.0, 0.0], 0.0),
            Seen::vehicle(CAR, [0.5, 0.0, 0.0], 0.0),
        ]);
        assert_eq!(moved, vec![Change::Moved(1), Change::Moved(0)]);
        assert_eq!(t.slot(0).unwrap().seen.p, [0.5, 0.0, 0.0]);
    }

    #[test]
    fn a_new_model_is_a_new_puppet() {
        let mut t = Tracker::new();
        t.step(&[Seen::vehicle(CAR, [0.0, 0.0, 0.0], 0.0)]);
        assert_eq!(t.step(&[Seen::vehicle(OTHER_CAR, [0.0, 0.0, 0.0], 0.0)]), vec![Change::Born(1)]);
        assert_eq!(t.len(), 2);
    }

    #[test]
    fn a_ped_and_a_car_never_share_a_puppet() {
        let mut t = Tracker::new();
        t.step(&[Seen::ped(MAN, [0.0, 0.0, 0.0], 0.0)]);
        assert_eq!(t.step(&[Seen::vehicle(MAN, [0.0, 0.0, 0.0], 0.0)]), vec![Change::Born(1)]);
    }

    #[test]
    fn a_teleport_past_the_match_range_is_a_new_entity() {
        let mut t = Tracker::new();
        t.step(&[Seen::ped(MAN, [0.0, 0.0, 0.0], 0.0)]);
        assert_eq!(
            t.step(&[Seen::ped(MAN, [MATCH_RANGE + 1.0, 0.0, 0.0], 0.0)]),
            vec![Change::Born(1)]
        );
    }

    #[test]
    fn an_entity_the_host_lost_is_deleted_after_three_packets() {
        let mut t = Tracker::new();
        t.step(&[Seen::ped(MAN, [0.0, 0.0, 0.0], 0.0)]);
        assert!(t.step(&[]).is_empty()); // one miss: still drawn
        assert!(t.step(&[]).is_empty()); // two
        assert_eq!(t.step(&[]), vec![Change::Died(0)]); // three: gone
        assert!(t.is_empty());
    }

    #[test]
    fn a_slot_is_reused_and_clearing_says_what_to_delete() {
        let mut t = Tracker::new();
        t.step(&[Seen::ped(MAN, [0.0, 0.0, 0.0], 0.0)]);
        t.step(&[]);
        t.step(&[]);
        t.step(&[]); // slot 0 freed
        assert_eq!(t.step(&[Seen::vehicle(CAR, [9.0, 0.0, 0.0], 0.0)]), vec![Change::Born(0)]);
        assert_eq!(t.clear(), vec![Change::Died(0)]);
        assert!(t.is_empty());
    }

    #[test]
    fn a_snapshot_entry_survives_the_round_trip() {
        let seen = Seen::vehicle(CAR, [1.5, -2.0, 3.25], 0.75);
        let text = serde_json::to_string(&seen).unwrap();
        let back: Seen = serde_json::from_str(&text).unwrap();
        assert_eq!(back, seen);
        assert_eq!(back.k, VEHICLE);
    }

    #[test]
    fn a_ped_carries_its_gun_and_its_health() {
        let seen = Seen::ped(MAN, [0.0; 3], 0.0).armed(0x5875_B5DC, 120);
        let back: Seen = serde_json::from_str(&serde_json::to_string(&seen).unwrap()).unwrap();
        assert_eq!(back.w, 0x5875_B5DC);
        assert_eq!(back.hp, 120);
        // An armed ped is still the same model and kind on the wire.
        assert_eq!(back.m, MAN);
        assert_eq!(back.k, PED);
        assert_eq!(Seen::vehicle(CAR, [0.0; 3], 0.0).w, 0);
    }

    #[test]
    fn mission_entities_always_win_priority_and_legacy_json_still_reads() {
        let legacy = r#"{"m":"0000000000AA0001","p":[1,2,3],"h":0.5,"k":0}"#;
        let parsed: Seen = serde_json::from_str(legacy).unwrap();
        assert!(!parsed.ms);
        assert_eq!(parsed.hd, DISP_NEUTRAL);

        let mut list = vec![
            Seen::ped(MAN, [1.0, 0.0, 0.0], 0.0),
            Seen::ped(MAN, [2.0, 0.0, 0.0], 0.0),
            Seen::ped(0xBB_0001, [50.0, 0.0, 0.0], 0.0).mission(true, DISP_HOSTILE),
            Seen::vehicle(CAR, [30.0, 0.0, 0.0], 0.0).mission(true, DISP_NEUTRAL),
        ];
        prioritize(&mut list, [0.0, 0.0, 0.0], 2);
        assert_eq!(list.len(), 2);
        assert!(list[0].ms && list[0].k == VEHICLE);
        assert!(list[1].ms && list[1].hd == DISP_HOSTILE);
    }

    #[test]
    fn vehicle_tracking_uses_wider_range_and_preserves_mission_identity() {
        // Vehicle moves 25 m between snapshots: stays matched because MATCH_RANGE_VEHICLE = 36 m.
        let mut t = Tracker::new();
        assert_eq!(t.step(&[Seen::vehicle(CAR, [0.0, 0.0, 0.0], 0.0)]), vec![Change::Born(0)]);
        assert_eq!(t.step(&[Seen::vehicle(CAR, [25.0, 0.0, 0.0], 0.1)]), vec![Change::Moved(0)]);
        assert_eq!(t.len(), 1);

        // Ped moving 25 m still starts a new slot (> MATCH_RANGE = 14 m).
        let mut tp = Tracker::new();
        assert_eq!(tp.step(&[Seen::ped(MAN, [0.0, 0.0, 0.0], 0.0)]), vec![Change::Born(0)]);
        assert_eq!(tp.step(&[Seen::ped(MAN, [25.0, 0.0, 0.0], 0.0)]), vec![Change::Born(1)]);

        // Mission entity matches its own mission slot even if an ambient one of the same model is closer.
        let mut tm = Tracker::new();
        tm.step(&[
            Seen::vehicle(CAR, [0.0, 0.0, 0.0], 0.0).mission(false, DISP_NEUTRAL),
            Seen::vehicle(CAR, [6.0, 0.0, 0.0], 0.0).mission(true, DISP_NEUTRAL),
        ]);
        let changes = tm.step(&[Seen::vehicle(CAR, [1.5, 0.0, 0.0], 0.0).mission(true, DISP_NEUTRAL)]);
        assert_eq!(changes, vec![Change::Moved(1)]);

        // New fields round-trip and legacy JSON still deserializes cleanly.
        let mut rich = Seen::vehicle(CAR, [1.0, 2.0, 3.0], 0.5).mission(true, DISP_HOSTILE);
        rich.fl = FL_HAS_DRIVER | FL_SIREN | FL_ON_FIRE;
        rich.eh = 320;
        rich.rot = [1.5, -2.5, 90.0];
        rich.dm = 0xABCD_1234_5678_90EF;
        let text = serde_json::to_string(&rich).unwrap();
        let back: Seen = serde_json::from_str(&text).unwrap();
        assert_eq!(back, rich);
        let legacy: Seen = serde_json::from_str(r#"{"m":"0000000000CA0001","p":[0,0,0],"h":0.0,"k":1}"#).unwrap();
        assert_eq!(legacy.fl, 0);
        assert_eq!(legacy.eh, 1000);
        assert_eq!(legacy.rot, [0.0; 3]);
        assert_eq!(legacy.dm, 0);
        assert_eq!((legacy.ty, legacy.dr, legacy.db), (0, 0, 0));
    }

    #[test]
    fn objects_and_vehicle_damage_masks_round_trip_and_cap() {
        let mut car = Seen::vehicle(CAR, [1.0, 2.0, 3.0], 0.5);
        car.ty = 0b00101;
        car.dr = 0b00010;
        car.db = 0b01000;
        let back: Seen = serde_json::from_str(&serde_json::to_string(&car).unwrap()).unwrap();
        assert_eq!((back.ty, back.dr, back.db), (0b00101, 0b00010, 0b01000));

        let obj = Seen::object(0xABCD_0001, [5.0, 6.0, 7.0], 1.0, [0.0, 1.5, 45.0]);
        assert_eq!(obj.k, OBJECT);
        assert!(obj.ms);
        let obj_back: Seen = serde_json::from_str(&serde_json::to_string(&obj).unwrap()).unwrap();
        assert_eq!(obj_back, obj);

        let mut list = vec![Seen::ped(MAN, [0.5, 0.0, 0.0], 0.0)];
        list.push(Seen::ped(0xBB_0001, [50.0, 0.0, 0.0], 0.0).mission(true, DISP_HOSTILE));
        for i in 0..12u64 {
            list.push(Seen::object(0xCC_0000 + i, [1.0 + i as f32, 0.0, 0.0], 0.0, [0.0; 3]));
        }
        prioritize(&mut list, [0.0; 3], 20);
        assert_eq!(list[0].m, 0xBB_0001);
        assert_eq!(list.iter().filter(|s| s.k == OBJECT).count(), 8);
        assert_eq!(list.last().unwrap().m, MAN);
    }
}
