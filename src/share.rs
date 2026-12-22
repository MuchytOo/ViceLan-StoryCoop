//! What the two halves of the mod share: the local player's state (written by
//! the script fiber, read by the net thread) and the other players' (the other
//! way round), plus what the HUD shows.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::entities::Seen;
use crate::proto::{Gun, Ride, Shot, World};
use crate::story::{Boom, Hit, Ping, Revive, StoryState};

/// How long the host's neighbourhood stays usable without a new packet.
const REMOTES_ALIVE: Duration = Duration::from_secs(2);

/// How long the host's story state stays fresh without a new packet.
const STORY_ALIVE: Duration = Duration::from_secs(5);

/// How many rounds may wait in either direction.  A burst is a dozen; past
/// this the oldest is dropped rather than the queue growing without end.
const MAX_SHOTS: usize = 96;
/// Max queued tactical pings, revives, or explosion events.
const MAX_EVENTS: usize = 16;

/// Latest decoded cutscene video frame received from the host.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u32>,
    pub at: Instant,
}

/// The local player, as the fiber last saw it.
#[derive(Debug, Clone)]
pub struct Local {
    pub p: [f32; 3],
    pub h: f32,
    pub hp: i32,
    pub alive: bool,
    pub at: Instant,
    /// The car this player is sitting in, when it is in one.
    pub vehicle: Option<Ride>,
    /// The gun in this player's hands, and whether it is firing.
    pub gun: Gun,
    /// The model this player is (`GET_ENTITY_MODEL`), so the other side draws
    /// the same character; `0` when unknown.
    pub model: u64,
    /// Combat/downed bitflags (`proto::PF_*`).
    pub pf: u8,
    /// Local vehicle license plate (if in a vehicle).
    pub plate: String,
    /// Local vehicle installed parts (up to 24).
    pub veh_parts: Vec<u32>,
    /// Local ped worn asset keys (up to 24).
    pub outfit: Vec<[u8; 12]>,
}

/// Another player, as their packets describe them.
#[derive(Debug, Clone)]
pub struct Peer {
    pub name: String,
    pub p: [f32; 3],
    pub h: f32,
    pub hp: i32,
    pub alive: bool,
    pub seen: Instant,
    /// The car this peer is sitting in, when the packet said it was in one.
    pub vehicle: Option<Ride>,
    /// The gun this peer has in hand, as their own game read it.
    pub gun: Gun,
    /// The character this peer plays, `0` when the packet did not say.
    pub model: u64,
    /// Combat/downed bitflags (`proto::PF_*`).
    pub pf: u8,
    /// Peer vehicle license plate.
    pub plate: String,
    /// Peer vehicle installed parts.
    pub veh_parts: Vec<u32>,
    /// Peer ped worn asset keys.
    pub outfit: Vec<[u8; 12]>,
}

/// What the HUD says.
#[derive(Debug, Clone, Default)]
pub struct Status {
    /// In a session (hosting or joined): off means nothing is sent.
    pub enabled: bool,
    pub connected: bool,
    /// The server this game dials (`IP:port`).
    pub server: String,
    pub code: String,
    pub lobby: String,
    /// The name this player is in the lobby under.
    pub name: String,
    pub players: Vec<String>,
    pub ping_ms: u32,
    /// `"host"` on the player whose lobby it is, `"client"` on the others.
    pub role: String,
    pub error: String,
    pub since: Option<Instant>,
    /// Last line worth logging, so the fiber logs a change once.
    pub note: String,
    /// The address (`IP:port`) the LAN relay running in this game is reached
    /// at, when there is one.
    pub lan_addr: String,
    /// Why the LAN relay is not running although it was asked to.
    pub lan_error: String,
    /// Story Co-op live status fields shown in the F2 STORY tab and HUD.
    pub story_in_mission: bool,
    pub story_in_cutscene: bool,
    pub story_objective: String,
    pub stream_active: bool,
    pub stream_viewers: usize,
    pub stream_status: String,
}

/// What the menu asks the net thread to do.  The thread owns the socket; the
/// fiber only ever queues these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Run the server in this game on `port` and open its lobby, under `code`
    /// (empty: keep the one in the settings, or make one up).
    Host { port: u16, max_players: u32, code: String },
    /// Join the lobby `code` on the server at `addr` (`IP` or `IP:port`).
    Join { addr: String, code: String },
    /// Leave the lobby and stop hosting.
    Leave,
    /// Play under another name: the session drops and dials the same lobby.
    Name(String),
}

pub struct Shared {
    local: Mutex<Option<Local>>,
    /// What this player's own game says: the fiber writes it, the net thread
    /// sends it when this player is the host.
    local_world: Mutex<Option<World>>,
    /// What the host's game says: the net thread writes it, the fiber applies
    /// it when this player is a client.
    world: Mutex<Option<World>>,
    /// The peds and vehicles around this player, for the net thread to send
    /// when this player is the host.
    local_remotes: Mutex<Option<Vec<Seen>>>,
    /// The peds and vehicles around the host, and when the packet arrived.
    remotes: Mutex<Option<(Vec<Seen>, Instant)>>,
    /// Host's own story state, written by fiber and sent by net thread.
    local_story: Mutex<Option<StoryState>>,
    /// Latest story state received from the host.
    story: Mutex<Option<(StoryState, Instant)>>,
    /// Peer UID of the lobby host, learned from packets with `r == "host"`.
    host_uid: Mutex<Option<String>>,
    /// This client's own lobby `player_uid` (for matching incoming `Revive.target`).
    my_uid: Mutex<String>,
    peers: Mutex<HashMap<String, Peer>>,
    status: Mutex<Status>,
    /// Queued menu actions, taken by the net thread.
    commands: Mutex<Vec<Command>>,
    /// Bumped when the session must drop and dial again (a rename, a new
    /// lobby); the relay loop compares it with the one it started with.
    epoch: AtomicU64,
    /// Rounds this game fired, waiting for the net thread to send them.
    fired: Mutex<Vec<Shot>>,
    /// Rounds the other players fired, waiting for the fiber to fire them here.
    shots: Mutex<Vec<(String, Shot)>>,
    /// Hits reported by this client against replicated host entities.
    hits_out: Mutex<Vec<Hit>>,
    /// Hits received by the host from clients against replicated host entities.
    hits_in: Mutex<Vec<(String, Hit)>>,
    pings_out: Mutex<VecDeque<Ping>>,
    pings_in: Mutex<VecDeque<(String, Ping)>>,
    revives_out: Mutex<VecDeque<Revive>>,
    revives_in: Mutex<VecDeque<(String, Revive)>>,
    booms_out: Mutex<VecDeque<Boom>>,
    booms_in: Mutex<VecDeque<(String, Boom)>>,
    /// Manual cutscene stream override on the host (never bumps session epoch).
    manual_cutscene: AtomicBool,
    /// One-shot rally request on the client (never bumps session epoch).
    rally_requested: AtomicBool,
    /// One-shot board host vehicle request on the client (never bumps epoch).
    board_requested: AtomicBool,
    /// One-shot ping request from keyboard/controller.
    ping_requested: AtomicBool,
    /// One-shot weapon sync request from client Story menu.
    sync_loadout_requested: AtomicBool,
    /// Latest decoded video frame from the host's cutscene stream.
    video_frame: Mutex<Option<VideoFrame>>,
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

impl Shared {
    pub fn new() -> Shared {
        Shared {
            local: Mutex::new(None),
            local_world: Mutex::new(None),
            world: Mutex::new(None),
            local_remotes: Mutex::new(None),
            remotes: Mutex::new(None),
            local_story: Mutex::new(None),
            story: Mutex::new(None),
            host_uid: Mutex::new(None),
            my_uid: Mutex::new(String::new()),
            peers: Mutex::new(HashMap::new()),
            status: Mutex::new(Status::default()),
            commands: Mutex::new(Vec::new()),
            epoch: AtomicU64::new(0),
            fired: Mutex::new(Vec::new()),
            shots: Mutex::new(Vec::new()),
            hits_out: Mutex::new(Vec::new()),
            hits_in: Mutex::new(Vec::new()),
            pings_out: Mutex::new(VecDeque::new()),
            pings_in: Mutex::new(VecDeque::new()),
            revives_out: Mutex::new(VecDeque::new()),
            revives_in: Mutex::new(VecDeque::new()),
            booms_out: Mutex::new(VecDeque::new()),
            booms_in: Mutex::new(VecDeque::new()),
            manual_cutscene: AtomicBool::new(false),
            rally_requested: AtomicBool::new(false),
            board_requested: AtomicBool::new(false),
            ping_requested: AtomicBool::new(false),
            sync_loadout_requested: AtomicBool::new(false),
            video_frame: Mutex::new(None),
        }
    }

    /// Queues one menu action for the net thread, and drops the session in
    /// progress: the thread that owns the socket only looks at the queue
    /// between two sessions, so without this a player in a lobby could not
    /// leave it or go to another one.
    pub fn ask(&self, command: Command) {
        if let Ok(mut queue) = self.commands.lock() {
            queue.push(command);
        }
        self.bump_epoch();
    }

    /// Everything the menu asked since the last call, oldest first.
    pub fn take_commands(&self) -> Vec<Command> {
        self.commands.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
    }

    /// Makes the running session drop and dial again.
    pub fn bump_epoch(&self) {
        self.epoch.fetch_add(1, Ordering::Relaxed);
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }

    /// One round this game fired, for the net thread.  A burst can produce
    /// more than a state packet could carry, so they are queued rather than
    /// squeezed into one: the queue is bounded, and the oldest goes first.
    pub fn fire(&self, shot: Shot) {
        if let Ok(mut queue) = self.fired.lock() {
            if queue.len() >= MAX_SHOTS {
                queue.remove(0);
            }
            queue.push(shot);
        }
    }

    /// The rounds fired since the last call, oldest first.
    pub fn take_fired(&self) -> Vec<Shot> {
        self.fired.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
    }

    /// One round another player fired, for the fiber.
    pub fn push_shot(&self, from: &str, shot: Shot) {
        if let Ok(mut queue) = self.shots.lock() {
            if queue.len() >= MAX_SHOTS {
                queue.remove(0);
            }
            queue.push((from.to_string(), shot));
        }
    }

    /// The rounds the other players fired since the last call, oldest first.
    pub fn take_shots(&self) -> Vec<(String, Shot)> {
        self.shots.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
    }

    pub fn set_local(&self, local: Option<Local>) {
        if let Ok(mut slot) = self.local.lock() {
            *slot = local;
        }
    }

    pub fn local(&self) -> Option<Local> {
        self.local.lock().ok().and_then(|l| l.clone())
    }

    /// The world this player's own game has, as the fiber last read it.
    pub fn set_local_world(&self, world: Option<World>) {
        if let Ok(mut slot) = self.local_world.lock() {
            *slot = world;
        }
    }

    pub fn local_world(&self) -> Option<World> {
        self.local_world.lock().ok().and_then(|w| *w)
    }

    /// The world the host's game has, as the net thread last heard it.
    pub fn set_world(&self, world: Option<World>) {
        if let Ok(mut slot) = self.world.lock() {
            *slot = world;
        }
    }

    pub fn world(&self) -> Option<World> {
        self.world.lock().ok().and_then(|w| *w)
    }

    /// The neighbourhood this player's own game has, as the fiber last read it.
    pub fn set_local_remotes(&self, list: Option<Vec<Seen>>) {
        if let Ok(mut slot) = self.local_remotes.lock() {
            *slot = list;
        }
    }

    pub fn local_remotes(&self) -> Option<Vec<Seen>> {
        self.local_remotes.lock().ok().and_then(|l| l.clone())
    }

    /// True when the host's latest snapshot includes any script/mission/event entity.
    pub fn local_has_mission_entities(&self) -> bool {
        self.local_remotes
            .lock()
            .ok()
            .and_then(|l| l.as_ref().map(|v| v.iter().any(|s| s.ms)))
            .unwrap_or(false)
    }

    /// The neighbourhood the host last sent.
    pub fn set_remotes(&self, list: Vec<Seen>) {
        if let Ok(mut slot) = self.remotes.lock() {
            *slot = Some((list, Instant::now()));
        }
    }

    /// The host's neighbourhood, while it is fresh.
    pub fn remotes(&self) -> Option<Vec<Seen>> {
        let slot = self.remotes.lock().ok()?;
        let (list, at) = slot.as_ref()?;
        if at.elapsed() > REMOTES_ALIVE {
            return None;
        }
        Some(list.clone())
    }

    /// The same list with the instant its packet arrived, so a caller can tell
    /// a new packet from the one it already applied.
    pub fn remotes_stamped(&self) -> Option<(Vec<Seen>, Instant)> {
        let slot = self.remotes.lock().ok()?;
        let (list, at) = slot.as_ref()?;
        if at.elapsed() > REMOTES_ALIVE {
            return None;
        }
        Some((list.clone(), *at))
    }

    pub fn clear_remotes(&self) {
        if let Ok(mut slot) = self.remotes.lock() {
            *slot = None;
        }
    }

    pub fn set_local_story(&self, story: Option<StoryState>) {
        if let Ok(mut slot) = self.local_story.lock() {
            *slot = story;
        }
    }

    pub fn local_story(&self) -> Option<StoryState> {
        self.local_story.lock().ok().and_then(|s| s.clone())
    }

    pub fn set_story(&self, story: StoryState) {
        if let Ok(mut slot) = self.story.lock() {
            *slot = Some((story, Instant::now()));
        }
    }

    pub fn story(&self) -> Option<StoryState> {
        let slot = self.story.lock().ok()?;
        let (story, at) = slot.as_ref()?;
        if at.elapsed() > STORY_ALIVE {
            return None;
        }
        Some(story.clone())
    }

    pub fn clear_story(&self) {
        if let Ok(mut slot) = self.story.lock() {
            *slot = None;
        }
    }

    pub fn set_host_uid(&self, uid: &str) {
        if !uid.is_empty()
            && let Ok(mut slot) = self.host_uid.lock()
        {
            *slot = Some(uid.to_string());
        }
    }

    pub fn host_uid(&self) -> Option<String> {
        self.host_uid.lock().ok().and_then(|s| s.clone())
    }

    pub fn set_my_uid(&self, uid: &str) {
        if let Ok(mut slot) = self.my_uid.lock() {
            *slot = uid.to_string();
        }
    }

    pub fn my_uid(&self) -> String {
        self.my_uid.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn clear_host_uid(&self) {
        if let Ok(mut slot) = self.host_uid.lock() {
            *slot = None;
        }
    }

    pub fn push_hit_out(&self, hit: Hit) {
        if let Ok(mut queue) = self.hits_out.lock() {
            if queue.len() >= MAX_SHOTS {
                queue.remove(0);
            }
            queue.push(hit);
        }
    }

    pub fn take_hits_out(&self) -> Vec<Hit> {
        self.hits_out.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
    }

    pub fn push_hit_in(&self, from: &str, hit: Hit) {
        if let Ok(mut queue) = self.hits_in.lock() {
            if queue.len() >= MAX_SHOTS {
                queue.remove(0);
            }
            queue.push((from.to_string(), hit));
        }
    }

    pub fn take_hits_in(&self) -> Vec<(String, Hit)> {
        self.hits_in.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
    }

    pub fn push_ping_out(&self, ping: Ping) {
        if let Ok(mut q) = self.pings_out.lock() {
            if q.len() >= MAX_EVENTS {
                q.pop_front();
            }
            q.push_back(ping);
        }
    }

    pub fn take_pings_out(&self) -> Vec<Ping> {
        self.pings_out.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default()
    }

    pub fn push_ping_in(&self, from: &str, ping: Ping) {
        if let Ok(mut q) = self.pings_in.lock() {
            if q.len() >= MAX_EVENTS {
                q.pop_front();
            }
            q.push_back((from.to_string(), ping));
        }
    }

    pub fn take_pings_in(&self) -> Vec<(String, Ping)> {
        self.pings_in.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default()
    }

    pub fn push_revive_out(&self, revive: Revive) {
        if let Ok(mut q) = self.revives_out.lock() {
            if q.len() >= MAX_EVENTS {
                q.pop_front();
            }
            q.push_back(revive);
        }
    }

    pub fn take_revives_out(&self) -> Vec<Revive> {
        self.revives_out.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default()
    }

    pub fn push_revive_in(&self, from: &str, revive: Revive) {
        if let Ok(mut q) = self.revives_in.lock() {
            if q.len() >= MAX_EVENTS {
                q.pop_front();
            }
            q.push_back((from.to_string(), revive));
        }
    }

    pub fn take_revives_in(&self) -> Vec<(String, Revive)> {
        self.revives_in.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default()
    }

    pub fn push_boom_out(&self, boom: Boom) {
        if let Ok(mut q) = self.booms_out.lock() {
            if q.len() >= MAX_EVENTS {
                q.pop_front();
            }
            q.push_back(boom);
        }
    }

    pub fn take_booms_out(&self) -> Vec<Boom> {
        self.booms_out.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default()
    }

    pub fn push_boom_in(&self, from: &str, boom: Boom) {
        if let Ok(mut q) = self.booms_in.lock() {
            if q.len() >= MAX_EVENTS {
                q.pop_front();
            }
            q.push_back((from.to_string(), boom));
        }
    }

    pub fn take_booms_in(&self) -> Vec<(String, Boom)> {
        self.booms_in.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default()
    }

    pub fn manual_cutscene(&self) -> bool {
        self.manual_cutscene.load(Ordering::Relaxed)
    }

    pub fn set_manual_cutscene(&self, on: bool) {
        self.manual_cutscene.store(on, Ordering::Relaxed);
    }

    pub fn toggle_manual_cutscene(&self) -> bool {
        !self.manual_cutscene.fetch_xor(true, Ordering::Relaxed)
    }

    pub fn request_rally(&self) {
        self.rally_requested.store(true, Ordering::Relaxed);
    }

    pub fn take_rally_request(&self) -> bool {
        self.rally_requested.swap(false, Ordering::Relaxed)
    }

    pub fn request_board(&self) {
        self.board_requested.store(true, Ordering::Relaxed);
    }

    pub fn take_board_request(&self) -> bool {
        self.board_requested.swap(false, Ordering::Relaxed)
    }

    pub fn request_ping(&self) {
        self.ping_requested.store(true, Ordering::Relaxed);
    }

    pub fn take_ping_request(&self) -> bool {
        self.ping_requested.swap(false, Ordering::Relaxed)
    }

    pub fn request_sync_loadout(&self) {
        self.sync_loadout_requested.store(true, Ordering::Relaxed);
    }

    pub fn take_sync_loadout_request(&self) -> bool {
        self.sync_loadout_requested.swap(false, Ordering::Relaxed)
    }

    pub fn set_video_frame(&self, width: u32, height: u32, bgra: Vec<u32>) {
        if let Ok(mut slot) = self.video_frame.lock() {
            let seq = slot.as_ref().map(|f| f.seq + 1).unwrap_or(1);
            *slot = Some(VideoFrame { seq, width, height, bgra, at: Instant::now() });
        }
    }

    pub fn take_video_frame_if_newer(&self, last_seq: u64) -> Option<VideoFrame> {
        let slot = self.video_frame.lock().ok()?;
        let frame = slot.as_ref()?;
        if frame.seq > last_seq {
            Some(frame.clone())
        } else {
            None
        }
    }

    pub fn clear_video_frame(&self) {
        if let Ok(mut slot) = self.video_frame.lock() {
            *slot = None;
        }
    }

    pub fn video_fresh(&self, within: Duration) -> bool {
        self.video_frame
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(|f| f.at.elapsed() <= within))
            .unwrap_or(false)
    }

    pub fn upsert_peer(&self, uid: &str, mut peer: Peer) {
        if let Ok(mut peers) = self.peers.lock() {
            if let Some(prev) = peers.get(uid) {
                let same_car = prev.vehicle.map(|v| v.m) == peer.vehicle.map(|v| v.m) && peer.vehicle.is_some();
                if same_car {
                    if peer.plate.is_empty() {
                        peer.plate = prev.plate.clone();
                    }
                    if peer.veh_parts.is_empty() {
                        peer.veh_parts = prev.veh_parts.clone();
                    }
                }
                if peer.outfit.is_empty() {
                    peer.outfit = prev.outfit.clone();
                }
            }
            peers.insert(uid.to_string(), peer);
        }
    }

    pub fn drop_peer(&self, uid: &str) {
        if let Ok(mut peers) = self.peers.lock() {
            peers.remove(uid);
        }
    }

    pub fn clear_peers(&self) {
        if let Ok(mut peers) = self.peers.lock() {
            peers.clear();
        }
    }

    pub fn peers(&self) -> Vec<(String, Peer)> {
        let now = Instant::now();
        let mut out: Vec<(String, Peer)> = match self.peers.lock() {
            Ok(peers) => peers.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            Err(_) => Vec::new(),
        };
        out.retain(|(_, p)| now.duration_since(p.seen) < Duration::from_secs(15));
        out.sort_by(|a, b| a.1.name.cmp(&b.1.name));
        out
    }

    pub fn status(&self) -> Status {
        self.status.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn update(&self, f: impl FnOnce(&mut Status)) {
        if let Ok(mut status) = self.status.lock() {
            f(&mut status);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(name: &str) -> Peer {
        Peer {
            name: name.into(),
            p: [0.0; 3],
            h: 0.0,
            hp: 100,
            alive: true,
            seen: Instant::now(),
            vehicle: None,
            gun: Gun::default(),
            model: 0,
            pf: 0,
            plate: String::new(),
            veh_parts: Vec::new(),
            outfit: Vec::new(),
        }
    }

    #[test]
    fn peers_are_kept_by_player_uid_and_sorted_by_name() {
        let s = Shared::new();
        s.upsert_peer("b", peer("zoe"));
        s.upsert_peer("a", peer("adam"));
        let names: Vec<String> = s.peers().into_iter().map(|(_, p)| p.name).collect();
        assert_eq!(names, vec!["adam", "zoe"]);
    }

    #[test]
    fn an_old_peer_is_no_longer_listed() {
        let s = Shared::new();
        let mut old = peer("gone");
        old.seen = Instant::now() - Duration::from_secs(60);
        s.upsert_peer("x", old);
        assert!(s.peers().is_empty());
    }

    #[test]
    fn the_hosts_world_and_our_own_are_kept_apart() {
        let s = Shared::new();
        let mine = World::at(9, 15, 1, 0);
        let theirs = World::at(21, 40, 2, 3);
        s.set_local_world(Some(mine));
        assert!(s.world().is_none());
        s.set_world(Some(theirs));
        assert_eq!(s.local_world(), Some(mine));
        assert_eq!(s.world(), Some(theirs));
        s.set_world(None);
        assert!(s.world().is_none());
    }

    #[test]
    fn a_neighbourhood_is_dropped_when_the_host_goes_quiet() {
        let s = Shared::new();
        assert!(s.remotes().is_none());
        s.set_remotes(vec![Seen::ped(1, [0.0; 3], 0.0)]);
        assert_eq!(s.remotes().unwrap().len(), 1);
        s.set_local_remotes(Some(vec![Seen::vehicle(2, [1.0; 3], 0.5)]));
        assert_eq!(s.local_remotes().unwrap()[0].m, 2);
        s.clear_remotes();
        assert!(s.remotes().is_none());
    }

    #[test]
    fn menu_actions_are_queued_once_and_taken_once() {
        let s = Shared::new();
        assert!(s.take_commands().is_empty());
        s.ask(Command::Leave);
        s.ask(Command::Join { addr: "192.168.1.20".into(), code: "ABC234".into() });
        assert_eq!(
            s.take_commands(),
            vec![Command::Leave, Command::Join { addr: "192.168.1.20".into(), code: "ABC234".into() }]
        );
        assert!(s.take_commands().is_empty());
    }

    #[test]
    fn a_menu_action_drops_the_session_it_was_asked_in() {
        let s = Shared::new();
        for command in [
            Command::Leave,
            Command::Host { port: 7777, max_players: 8, code: String::new() },
            Command::Name("moi".into()),
        ] {
            let epoch = s.epoch();
            s.ask(command);
            assert_ne!(s.epoch(), epoch);
        }
    }

    #[test]
    fn an_epoch_change_is_what_drops_a_session() {
        let s = Shared::new();
        let before = s.epoch();
        s.bump_epoch();
        assert_ne!(s.epoch(), before);
    }

    #[test]
    fn the_local_state_is_the_last_one_written() {
        let s = Shared::new();
        assert!(s.local().is_none());
        s.set_local(Some(Local {
            p: [1.0, 2.0, 3.0],
            h: 1.0,
            hp: 200,
            alive: true,
            at: Instant::now(),
            vehicle: None,
            gun: Gun::default(),
            model: 0,
            pf: 0,
            plate: String::new(),
            veh_parts: Vec::new(),
            outfit: Vec::new(),
        }));
        assert_eq!(s.local().unwrap().p, [1.0, 2.0, 3.0]);
        s.set_local(None);
        assert!(s.local().is_none());
    }

    #[test]
    fn shots_are_queued_once_and_taken_once() {
        let s = Shared::new();
        assert!(s.take_fired().is_empty());
        assert!(s.take_shots().is_empty());
        let a = Shot::new(1, [0.0; 3], [1.0; 3], 20);
        let b = Shot::new(2, [2.0; 3], [3.0; 3], 30);
        s.fire(a);
        s.fire(b);
        assert_eq!(s.take_fired(), vec![a, b]);
        assert!(s.take_fired().is_empty());
        s.push_shot("peer", a);
        let got = s.take_shots();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "peer");
        assert_eq!(got[0].1, a);
        assert!(s.take_shots().is_empty());
    }

    #[test]
    fn a_burst_is_bounded_in_both_directions() {
        let s = Shared::new();
        for i in 0..(MAX_SHOTS as i32 + 10) {
            s.fire(Shot::new(1, [0.0; 3], [0.0; 3], i));
            s.push_shot("p", Shot::new(1, [0.0; 3], [0.0; 3], i));
        }
        let fired = s.take_fired();
        assert_eq!(fired.len(), MAX_SHOTS);
        // The oldest went, the newest stayed.
        assert_eq!(fired.last().unwrap().dm, MAX_SHOTS as i32 + 9);
        assert_eq!(s.take_shots().len(), MAX_SHOTS);
    }

    #[test]
    fn story_state_hits_flags_and_video_frames_work() {
        let s = Shared::new();
        assert!(s.story().is_none());
        let st = StoryState { r: "host".into(), m: true, c: true, o: "Follow Lucia".into(), ..StoryState::default() };
        s.set_local_story(Some(st.clone()));
        assert_eq!(s.local_story(), Some(st.clone()));
        s.set_story(st.clone());
        assert_eq!(s.story(), Some(st));
        s.clear_story();
        assert!(s.story().is_none());

        let hit = Hit::new(0x1234, [1.0, 2.0, 3.0], 99, 25, 0, true);
        s.push_hit_out(hit);
        assert_eq!(s.take_hits_out(), vec![hit]);
        assert!(s.take_hits_out().is_empty());
        s.push_hit_in("cli", hit);
        assert_eq!(s.take_hits_in(), vec![("cli".into(), hit)]);
        assert!(s.take_hits_in().is_empty());

        let ep = s.epoch();
        assert!(s.toggle_manual_cutscene());
        assert!(s.manual_cutscene());
        assert!(!s.toggle_manual_cutscene());
        s.request_rally();
        assert!(s.take_rally_request());
        assert!(!s.take_rally_request());
        s.request_board();
        assert!(s.take_board_request());
        assert!(!s.take_board_request());
        s.request_ping();
        assert!(s.take_ping_request());
        assert!(!s.take_ping_request());
        s.request_sync_loadout();
        assert!(s.take_sync_loadout_request());
        assert!(!s.take_sync_loadout_request());
        assert_eq!(s.epoch(), ep, "story flags must not disconnect the lobby");

        assert!(!s.video_fresh(Duration::from_secs(1)));
        s.set_video_frame(2, 2, vec![0xFF00_0000; 4]);
        assert!(s.video_fresh(Duration::from_secs(1)));
        let f = s.take_video_frame_if_newer(0).unwrap();
        assert_eq!((f.seq, f.width, f.height), (1, 2, 2));
        assert!(s.take_video_frame_if_newer(1).is_none());
        s.clear_video_frame();
        assert!(!s.video_fresh(Duration::from_secs(1)));
    }

    #[test]
    fn ping_revive_boom_queues_and_peer_preservation() {
        let s = Shared::new();
        s.set_my_uid("u-123");
        assert_eq!(s.my_uid(), "u-123");

        let pg = Ping::new("Lucia", [1.0, 2.0, 3.0], 1);
        s.push_ping_out(pg.clone());
        assert_eq!(s.take_pings_out(), vec![pg.clone()]);
        s.push_ping_in("u-2", pg.clone());
        assert_eq!(s.take_pings_in(), vec![("u-2".into(), pg)]);

        let rv = Revive::new("Jason", "u-123");
        s.push_revive_out(rv.clone());
        assert_eq!(s.take_revives_out(), vec![rv.clone()]);
        s.push_revive_in("u-2", rv.clone());
        assert_eq!(s.take_revives_in(), vec![("u-2".into(), rv)]);

        let bm = Boom::new([3.0, 4.0, 5.0], 2, 1.0);
        s.push_boom_out(bm);
        assert_eq!(s.take_booms_out(), vec![bm]);
        s.push_boom_in("u-2", bm);
        assert_eq!(s.take_booms_in(), vec![("u-2".into(), bm)]);

        let mut p1 = peer("Jason");
        p1.vehicle = Some(Ride::driver(0x1111, [0.0; 3], 0.0, 3));
        p1.plate = "ABC  123".into();
        p1.veh_parts = vec![7, 8];
        p1.outfit = vec![[1; 12]];
        s.upsert_peer("u-1", p1);

        // Same car, throttled empty plate/parts/outfit -> preserved.
        let mut p2 = peer("Jason");
        p2.vehicle = Some(Ride::driver(0x1111, [1.0, 0.0, 0.0], 0.0, 3));
        s.upsert_peer("u-1", p2);
        let kept = s.peers()[0].1.clone();
        assert_eq!(kept.plate, "ABC  123");
        assert_eq!(kept.veh_parts, vec![7, 8]);
        assert_eq!(kept.outfit, vec![[1; 12]]);

        // Different car -> plate and parts cleared, outfit still kept.
        let mut p3 = peer("Jason");
        p3.vehicle = Some(Ride::driver(0x2222, [2.0, 0.0, 0.0], 0.0, 3));
        s.upsert_peer("u-1", p3);
        let switched = s.peers()[0].1.clone();
        assert!(switched.plate.is_empty());
        assert!(switched.veh_parts.is_empty());
        assert_eq!(switched.outfit, vec![[1; 12]]);
    }
}
