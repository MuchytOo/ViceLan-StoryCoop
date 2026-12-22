//! The connection: one WebSocket to the server, the lobby, and the relay loop.
//!
//! One thread owns the socket and does everything blocking; the script fiber
//! only reads and writes the [`Shared`] state.  A disconnect is never fatal:
//! the loop backs off and dials again.
//!
//! A session is one of two things, both picked in the menu:
//!
//! * **host**: this game runs the server ([`crate::relay`]) on its port and
//!   opens the lobby under its code, then plays in it like everybody else;
//! * **join**: this game dials another PC's server and enters the lobby by
//!   its code.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::config::{Config, Mode};
use crate::entities::Seen;
use crate::live::Live;
use crate::netio::Url;
use crate::proto::{self, Gun, Message, Shot, State};
use crate::share::{Command, Peer, Shared};
use crate::story::{Boom, Hit, Ping, Revive, StoryState};
use crate::ws::{Event, Ws};

/// Where the net thread writes what happened.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// What a session returns when it has to give way to another one: not a
/// failure, and no line to log as one.
const CHANGED: &str = "settings changed";

/// The role of the player whose lobby it is.
const HOST: &str = "host";

/// The product this mod is, as it introduces itself to the server.
const GAME_ID: &str = "america";

/// One menu action, written into the settings: the session loop reads them
/// back and the file remembers them for the next start.
fn apply(command: Command, shared: &Shared, live: &Live, log: &Log) {
    let mut cfg = live.config();
    match command {
        Command::Host { port, max_players, code } => {
            cfg.mode = Mode::Host;
            cfg.port = if port >= 1024 { port } else { crate::config::DEFAULT_PORT };
            cfg.max_players = max_players.clamp(1, 64);
            if let Some(code) = crate::config::clean_code(&code) {
                cfg.host_code = code;
            }
            if cfg.host_code.is_empty() {
                cfg.host_code = crate::relay::make_code();
            }
            cfg.enabled = true;
            (log)(&format!("vicelan: hosting lobby {} on port {}", cfg.host_code, cfg.port));
        }
        Command::Join { addr, code } => {
            cfg.mode = Mode::Join;
            cfg.join_addr = crate::config::clean_host(&addr);
            cfg.join_code = crate::config::clean_code(&code).unwrap_or_default();
            cfg.enabled = true;
            (log)(&format!("vicelan: joining {} on {}", cfg.join_code, cfg.join_addr));
        }
        Command::Leave => {
            cfg.enabled = false;
            (log)("vicelan: left the lobby");
        }
        Command::Name(name) => {
            (log)(&format!("vicelan: playing as {}", if name.is_empty() { "(server's pick)" } else { &name }));
            cfg.name = name;
        }
    }
    live.save(&cfg);
    shared.bump_epoch();
}

/// The server this session dials: this game's own when it hosts.
pub fn server_of(cfg: &Config) -> Result<String, String> {
    let mk = if cfg.menu_key.is_empty() { "F2".into() } else { cfg.menu_key.to_ascii_uppercase() };
    match cfg.mode {
        Mode::Host => Ok(format!("127.0.0.1:{}", cfg.port)),
        Mode::Join if cfg.join_addr.is_empty() => Err(format!("no server address: {mk} > Join")),
        Mode::Join if cfg.join_code.is_empty() => Err(format!("no lobby code: {mk} > Join")),
        Mode::Join => Ok(cfg.join_addr.clone()),
    }
}

/// Connects, relays, and reconnects, for the life of the process.  The settings
/// are read again every round, so the menu (or a hand edit of the file) can end
/// the session or move it elsewhere.
pub fn run(shared: Arc<Shared>, live: Arc<Live>, log: Log) -> ! {
    let served = Arc::clone(&shared);
    let serving_live = Arc::clone(&live);
    let serving_log = Arc::clone(&log);
    let _ = std::thread::Builder::new()
        .name("vicelan-server".into())
        .spawn(move || lan_server(served, serving_live, serving_log));

    let mut backoff = 2u64;
    loop {
        for command in shared.take_commands() {
            apply(command, &shared, &live, &log);
        }
        let cfg = live.config();
        if !cfg.enabled {
            let mk = if cfg.menu_key.is_empty() { "F2".into() } else { cfg.menu_key.to_ascii_uppercase() };
            shared.update(|s| {
                s.enabled = false;
                s.connected = false;
                s.players.clear();
                s.role.clear();
                s.code.clear();
                s.lobby.clear();
                s.error.clear();
                s.server.clear();
                s.note = format!("ViceLAN: not in a lobby ({mk})");
            });
            shared.clear_peers();
            shared.set_world(None);
            shared.clear_remotes();
            shared.clear_story();
            shared.clear_host_uid();
            shared.clear_video_frame();
            backoff = 2;
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        shared.update(|s| s.enabled = true);
        let started = Instant::now();
        let epoch = shared.epoch();
        match session(&shared, &cfg, &live, &log, epoch) {
            Err(why) if why == CHANGED => {
                // The menu asked for something else: dial it straight away.
                backoff = 2;
                shared.update(|s| s.connected = false);
                continue;
            }
            Err(why) => {
                (log)(&format!("vicelan: {why}"));
                shared.update(|s| {
                    s.connected = false;
                    s.error = why.clone();
                    s.players.clear();
                    s.role.clear();
                    s.story_in_mission = false;
                    s.story_in_cutscene = false;
                    s.story_objective.clear();
                    s.note = format!("ViceLAN: {why}");
                });
                shared.clear_peers();
                shared.set_world(None);
                shared.clear_remotes();
                shared.clear_story();
                shared.clear_host_uid();
                shared.clear_video_frame();
            }
            Ok(()) => {}
        }
        // A session that lasted is not a failure loop: start the wait over.
        if started.elapsed() > Duration::from_secs(30) {
            backoff = 2;
        }
        let jitter = Duration::from_millis(u64::from((started.elapsed().subsec_nanos()) % 1000));
        let wait = Duration::from_secs(backoff) + jitter;
        (log)(&format!("vicelan: retrying in {} s", wait.as_secs()));
        shared.update(|s| s.connected = false);
        // The wait ends early when the menu asks for something.
        let until = Instant::now() + wait;
        while Instant::now() < until && shared.epoch() == epoch {
            std::thread::sleep(Duration::from_millis(100));
        }
        backoff = (backoff * 2).min(30);
    }
}

/// Keeps the server in this game running while this game hosts, on the port
/// the settings name, and stops it when that changes.
fn lan_server(shared: Arc<Shared>, live: Arc<Live>, log: Log) -> ! {
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut running: Option<(u16, Arc<AtomicBool>)> = None;
    loop {
        let cfg = live.config();
        let wanted = (cfg.enabled && cfg.mode == Mode::Host).then_some(cfg.port);
        if let Some((port, stop)) = &running {
            // A server that could not start stays stopped until the session or
            // the port changes, rather than being retried twice a second.
            if wanted != Some(*port) {
                stop.store(true, Ordering::Relaxed);
                running = None;
                shared.update(|s| s.lan_addr.clear());
            }
        }
        if running.is_none()
            && let Some(port) = wanted
        {
            let stop = Arc::new(AtomicBool::new(false));
            let (flag, line_log) = (Arc::clone(&stop), Arc::clone(&log));
            let failed = Arc::clone(&shared);
            let spawned = std::thread::Builder::new().name("vicelan-listen".into()).spawn(move || {
                let relay_log: crate::relay::Log = Arc::new(move |line: &str| (line_log)(line));
                if let Err(why) = crate::relay::serve(port, Arc::clone(&flag), relay_log) {
                    failed.update(|s| {
                        s.lan_error = why;
                        s.lan_addr.clear();
                    });
                    flag.store(true, Ordering::Relaxed);
                }
            });
            if spawned.is_ok() {
                let ip = crate::relay::local_ip().unwrap_or_else(|| "this PC's IP".into());
                shared.update(|s| {
                    s.lan_error.clear();
                    s.lan_addr = format!("{ip}:{port}");
                });
                running = Some((port, stop));
            }
        }
        if wanted.is_none() {
            shared.update(|s| s.lan_error.clear());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn session(shared: &Shared, cfg: &Config, live: &Live, log: &Log, epoch: u64) -> Result<(), String> {
    let server = server_of(cfg)?;
    shared.update(|s| {
        s.server = server.clone();
        s.error.clear();
    });
    let version = live.version();
    // Our own server may be a moment from listening: give it that moment.
    let tries = if cfg.mode == Mode::Host { 8 } else { 1 };
    let url = Url::parse(&format!("ws://{server}/ws"))?;
    let mut ws = None;
    let mut failure = String::new();
    for _ in 0..tries {
        match Ws::connect(&url) {
            Ok(socket) => {
                ws = Some(socket);
                break;
            }
            Err(why) => failure = why,
        }
        if epoch != shared.epoch() {
            return Err(CHANGED.into());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let Some(mut ws) = ws else {
        let busy = shared.status().lan_error;
        return Err(if cfg.mode == Mode::Host && !busy.is_empty() {
            busy
        } else {
            format!("no server at {server} ({failure})")
        });
    };
    ws.send_text(&proto::envelope(
        "hello",
        json!({
            "version": proto::PROTOCOL,
            "build": crate::VERSION,
            "game_id": GAME_ID,
        }),
    ))?;
    wait_for(&mut ws, "hello_ack", Duration::from_secs(10))?;
    if epoch != shared.epoch() {
        return Err(CHANGED.into());
    }
    let mut joined = enter_lobby(ws, cfg).map_err(|why| {
        if why.starts_with("lobby_not_found") {
            format!("no lobby {} on {server}", cfg.join_code)
        } else {
            why
        }
    })?;
    (log)(&format!(
        "vicelan: {} of lobby {} on {server} ({} players)",
        joined.role,
        joined.code,
        joined.players.len().max(1)
    ));
    relay(shared, cfg, live, log, &mut joined, version, epoch)
}

/// The socket, in the lobby.
struct Joined {
    ws: Ws,
    lobby: String,
    code: String,
    players: Vec<String>,
    me: String,
    me_uid: String,
    /// `"host"` when we opened the lobby, `"client"` when we joined one: the
    /// host's game owns the world the others copy.
    role: String,
}

/// Our state out, theirs in, until the socket dies or the settings change.
fn relay(
    shared: &Shared,
    cfg: &Config,
    live: &Live,
    log: &Log,
    joined: &mut Joined,
    version: u64,
    epoch: u64,
) -> Result<(), String> {
    let Joined { ws, lobby, code, players, me, me_uid, role } = joined;
    let (lobby_id, code, me, role) = (lobby.as_str(), code.as_str(), me.as_str(), role.as_str());
    shared.set_my_uid(me_uid);
    shared.update(|s| {
        s.connected = true;
        s.lobby = lobby_id.to_string();
        s.code = code.to_string();
        s.name = me.to_string();
        s.players = players.clone();
        s.role = role.to_string();
        s.error.clear();
        s.note = format!("ViceLAN: lobby {code}");
        s.since = Some(Instant::now());
    });
    let period = Duration::from_millis(1000 / cfg.sync_hz.clamp(1, 30) as u64);
    let story_period = Duration::from_millis(250);
    let mut next_state = Instant::now();
    let mut next_entities = Instant::now();
    let mut next_story = Instant::now();
    type StoryKey = (bool, bool, bool, bool, String, u32, bool, bool, u16, bool, bool, u32, u32);
    let mut last_story_key: Option<StoryKey> = None;
    let mut last_plate = String::new();
    let mut last_parts: Vec<u32> = Vec::new();
    let mut next_veh_meta = Instant::now();
    let mut last_outfit: Vec<[u8; 12]> = Vec::new();
    let mut next_outfit = Instant::now();
    let mut next_ping = Instant::now();
    let mut ping_ms = 0u32;
    loop {
        if live.version() != version || shared.epoch() != epoch {
            return Err(CHANGED.to_string());
        }
        let now = Instant::now();
        if now >= next_state {
            next_state = now + period;
            if let Some(local) = shared.local() {
                let mut packet =
                    State::alive(me, local.p, local.h, local.hp, local.alive).owned_by(role);
                // A player in a car sends the car, not just where he is in it:
                // the other side then draws a car instead of a pedestrian
                // chasing one at walking speed.
                if let Some(ride) = local.vehicle {
                    packet = packet.with_ride(ride);
                }
                // What is in this player's hands, so the other side can put the
                // same gun in the puppet's: a player carrying a rifle reads as
                // one from across the street, not as a man with empty hands.
                packet = packet.with_gun(local.gun).with_model(local.model);
                packet.pf = local.pf;
                if local.vehicle.is_some()
                    && (!local.plate.is_empty() || !local.veh_parts.is_empty())
                    && (local.plate != last_plate || local.veh_parts != last_parts || now >= next_veh_meta)
                {
                    packet.pl = local.plate.clone();
                    packet.vp = local.veh_parts.clone();
                    last_plate = local.plate;
                    last_parts = local.veh_parts;
                    next_veh_meta = now + Duration::from_secs(3);
                } else if local.vehicle.is_none() {
                    last_plate.clear();
                    last_parts.clear();
                }
                if !local.outfit.is_empty() && (local.outfit != last_outfit || now >= next_outfit) {
                    packet.of = local.outfit.iter().map(proto::encode_worn_key).collect();
                    last_outfit = local.outfit;
                    next_outfit = now + Duration::from_secs(5);
                }
                // The host's game owns the clock, the weather and the police;
                // the other clients copy them (see `game::follow`).
                if role == HOST
                    && let Some(world) = shared.local_world()
                {
                    packet = packet.with_world(world);
                }
                ws.send_text(&proto::envelope(
                    "relay",
                    json!({ "lobby_id": lobby_id, "data": packet.value() }),
                ))?;
            }
        }
        // The rounds fired since the last pass, on their own messages: a burst
        // is faster than the state rate, and a bullet that waited for the next
        // packet would land after the player had moved.
        for shot in shared.take_fired() {
            ws.send_text(&proto::envelope(
                "relay",
                json!({ "lobby_id": lobby_id, "data": shot.value() }),
            ))?;
        }
        // Co-op damage reports against replicated host entities.
        for hit in shared.take_hits_out() {
            ws.send_text(&proto::envelope(
                "relay",
                json!({ "lobby_id": lobby_id, "data": hit.value() }),
            ))?;
        }
        // Tactical pings, revives, and explosions.
        for ping in shared.take_pings_out() {
            ws.send_text(&proto::envelope(
                "relay",
                json!({ "lobby_id": lobby_id, "data": ping.value() }),
            ))?;
        }
        for revive in shared.take_revives_out() {
            ws.send_text(&proto::envelope(
                "relay",
                json!({ "lobby_id": lobby_id, "data": revive.value() }),
            ))?;
        }
        for boom in shared.take_booms_out() {
            ws.send_text(&proto::envelope(
                "relay",
                json!({ "lobby_id": lobby_id, "data": boom.value() }),
            ))?;
        }
        // Authoritative Story Co-op state from the host (immediate on change,
        // otherwise every 250 ms).
        if role == HOST
            && cfg.story_coop
            && let Some(mut story) = shared.local_story()
        {
            let key = story.change_key();
            let changed = match &last_story_key {
                Some(prev) => {
                    prev.0 != key.0
                        || prev.1 != key.1
                        || prev.2 != key.2
                        || prev.3 != key.3
                        || prev.4 != key.4
                        || prev.5 != key.5
                        || prev.6 != key.6
                        || prev.7 != key.7
                        || prev.8 != key.8
                        || prev.9 != key.9
                        || prev.10 != key.10
                        || prev.11 != key.11
                        || prev.12 != key.12
                }
                None => true,
            };
            if changed || now >= next_story {
                next_story = now + story_period;
                last_story_key = Some((
                    key.0,
                    key.1,
                    key.2,
                    key.3,
                    key.4.to_string(),
                    key.5,
                    key.6,
                    key.7,
                    key.8,
                    key.9,
                    key.10,
                    key.11,
                    key.12,
                ));
                story.r = HOST.to_string();
                ws.send_text(&proto::envelope(
                    "relay",
                    json!({ "lobby_id": lobby_id, "data": story.value() }),
                ))?;
            }
        }
        // The host's neighbourhood: the peds and the vehicles around it, on
        // their own packet, so a client can rebuild what it would not see.
        if cfg.entities && now >= next_entities {
            let ent_hz = if role == HOST
                && cfg.story_coop
                && (shared.status().story_in_mission || shared.local_has_mission_entities())
            {
                cfg.ent_hz.clamp(1, 15).max(12)
            } else {
                cfg.ent_hz.clamp(1, 15)
            };
            next_entities = now + Duration::from_millis(1000 / ent_hz as u64);
            if role == HOST
                && let Some(list) = shared.local_remotes()
            {
                ws.send_text(&proto::envelope(
                    "relay",
                    json!({
                        "lobby_id": lobby_id,
                        "data": { "t": "e", "r": HOST, "e": list },
                    }),
                ))?;
            }
        }
        if now >= next_ping {
            next_ping = now + Duration::from_secs(20);
            ws.send_text(&proto::envelope(
                "ping",
                json!({ "ts": now_millis() }),
            ))?;
        }
        if let Some(event) = ws.next(Duration::from_millis(10))? {
            match event {
                Event::Closed => return Err("the server closed the connection".into()),
                Event::Text(text) => {
                    let changed = handle(shared, &text, players, &mut ping_ms, log)?;
                    if changed {
                        let list = players.clone();
                        shared.update(|s| {
                            s.players = list.clone();
                            s.ping_ms = ping_ms;
                        });
                    }
                }
            }
        }
    }
}

/// Opens the lobby (host) or enters it (join), and says what the server
/// answered.
fn enter_lobby(mut ws: Ws, cfg: &Config) -> Result<Joined, String> {
    let mut payload = json!({ "game_id": GAME_ID, "max_players": cfg.max_players });
    if !cfg.name.is_empty() {
        payload["username"] = Value::String(cfg.name.clone());
    }
    let (op, answer, role) = match cfg.mode {
        Mode::Host => {
            // The host names its code: after a restart, the others come back
            // to the same lobby with the code they already have.
            payload["code"] = Value::String(cfg.host_code.clone());
            ("create_lobby", "lobby_created", HOST)
        }
        Mode::Join => {
            payload["code"] = Value::String(cfg.join_code.clone());
            ("join", "lobby_info", "client")
        }
    };
    ws.send_text(&proto::envelope(op, payload))?;
    let reply = wait_for(&mut ws, answer, Duration::from_secs(10))?;
    let lobby = reply.text("lobby_id");
    if lobby.is_empty() {
        return Err("the server put us in no lobby".into());
    }
    let code = reply.text("code");
    let (players, me, me_uid) = lobby_people(&reply.payload);
    Ok(Joined { ws, lobby, code, players, me, me_uid, role: role.into() })
}

/// The players a lobby payload lists, which of them is us, and our `player_uid`.
fn lobby_people(payload: &Value) -> (Vec<String>, String, String) {
    let me_uid = payload.get("player_uid").and_then(Value::as_str).unwrap_or_default().to_string();
    let mut names = Vec::new();
    let mut me = String::new();
    if let Some(players) = payload.get("players").and_then(Value::as_array) {
        for player in players {
            let uid = player.get("player_uid").and_then(Value::as_str).unwrap_or_default();
            let name = player.get("username").and_then(Value::as_str).unwrap_or_default();
            let name = if name.is_empty() { short(uid) } else { name.to_string() };
            if !me_uid.is_empty() && uid == me_uid {
                me = name.clone();
            }
            names.push(name);
        }
    }
    if me.is_empty() {
        me = names.first().cloned().unwrap_or_default();
    }
    (names, me, me_uid)
}

/// One message from the server. `Ok(true)` when the player list changed.
fn handle(
    shared: &Shared,
    text: &str,
    players: &mut Vec<String>,
    ping_ms: &mut u32,
    log: &Log,
) -> Result<bool, String> {
    let message = Message::parse(text)?;
    if let Some((code, why)) = message.error() {
        (log)(&format!("vicelan: server error {code}: {why}"));
        return Err(format!("{code}: {why}"));
    }
    match message.op.as_str() {
        "data_relay" => {
            let from = message.text("from");
            let data = message.payload.get("data").cloned().unwrap_or(Value::Null);
            // A round another player fired: the fiber fires it in this world,
            // so the bullet, the impact and the damage are this game's own.
            if data.get("t").and_then(Value::as_str) == Some("f") {
                if let Ok(shot) = serde_json::from_value::<Shot>(data) {
                    shared.push_shot(&from, shot);
                }
                return Ok(false);
            }
            // Co-op hit report against a replicated host entity (`t` = "h").
            if data.get("t").and_then(Value::as_str) == Some("h") {
                if let Ok(hit) = serde_json::from_value::<Hit>(data) {
                    shared.push_hit_in(&from, hit);
                }
                return Ok(false);
            }
            // Tactical world ping (`t` = "pg").
            if data.get("t").and_then(Value::as_str) == Some("pg") {
                if let Ok(ping) = serde_json::from_value::<Ping>(data) {
                    shared.push_ping_in(&from, ping);
                }
                return Ok(false);
            }
            // Co-op downed revive signal (`t` = "rv").
            if data.get("t").and_then(Value::as_str) == Some("rv") {
                if let Ok(revive) = serde_json::from_value::<Revive>(data) {
                    shared.push_revive_in(&from, revive);
                }
                return Ok(false);
            }
            // Synced explosion (`t` = "x").
            if data.get("t").and_then(Value::as_str) == Some("x") {
                if let Ok(boom) = serde_json::from_value::<Boom>(data) {
                    shared.push_boom_in(&from, boom);
                }
                return Ok(false);
            }
            // Authoritative Story Co-op state (`t` = "st"): host only.
            if data.get("t").and_then(Value::as_str) == Some("st") {
                let host = data.get("r").and_then(Value::as_str) == Some(HOST);
                if host
                    && let Ok(story) = serde_json::from_value::<StoryState>(data)
                {
                    shared.set_host_uid(&from);
                    shared.set_story(story);
                }
                return Ok(false);
            }
            // The host's neighbourhood is its own packet kind (`t` = "e").
            if data.get("t").and_then(Value::as_str) == Some("e") {
                let host = data.get("r").and_then(Value::as_str) == Some(HOST);
                if host
                    && let Some(list) = data.get("e")
                    && let Ok(list) = serde_json::from_value::<Vec<Seen>>(list.clone())
                {
                    shared.set_remotes(list);
                }
                return Ok(false);
            }
            let Ok(state) = serde_json::from_value::<State>(data) else { return Ok(false) };
            if !state.is_state() {
                if state.t == "bye" {
                    shared.drop_peer(&from);
                    if shared.host_uid().as_deref() == Some(from.as_str()) {
                        shared.clear_host_uid();
                    }
                }
                return Ok(false);
            }
            // A host says what its game has; the others follow it.
            if state.from_host() {
                shared.set_host_uid(&from);
                if let Some(world) = state.world() {
                    shared.set_world(Some(world));
                }
            }
            let name = if state.n.is_empty() { short(&from) } else { state.n.clone() };
            let outfit: Vec<[u8; 12]> = state
                .of
                .iter()
                .filter_map(|s| proto::decode_worn_key(s))
                .take(24)
                .collect();
            shared.upsert_peer(
                &from,
                Peer {
                    name,
                    p: state.p,
                    h: state.h,
                    hp: state.hp,
                    alive: state.a,
                    seen: Instant::now(),
                    vehicle: state.v,
                    gun: state.g.unwrap_or_else(Gun::default),
                    model: state.pm,
                    pf: state.pf,
                    plate: state.pl,
                    veh_parts: state.vp.into_iter().take(24).collect(),
                    outfit,
                },
            );
            Ok(false)
        }
        "player_joined" => {
            let player = message.payload.get("player").cloned().unwrap_or(Value::Null);
            let uid = player.get("player_uid").and_then(Value::as_str).unwrap_or_default();
            let name = player.get("username").and_then(Value::as_str).unwrap_or_default();
            let name = if name.is_empty() { short(uid) } else { name.to_string() };
            (log)(&format!("vicelan: {name} joined"));
            if !name.is_empty() && !players.contains(&name) {
                players.push(name);
            }
            Ok(true)
        }
        "player_left" => {
            let player = message.payload.get("player").cloned().unwrap_or(Value::Null);
            let uid = player.get("player_uid").and_then(Value::as_str).unwrap_or_default();
            let name = player.get("username").and_then(Value::as_str).unwrap_or_default();
            let name = if name.is_empty() { short(uid) } else { name.to_string() };
            (log)(&format!("vicelan: {name} left"));
            players.retain(|p| p != &name);
            shared.drop_peer(uid);
            if shared.host_uid().as_deref() == Some(uid) {
                shared.clear_host_uid();
            }
            Ok(true)
        }
        "lobby_info" => {
            let (people, _, _) = lobby_people(&message.payload);
            *players = people;
            Ok(true)
        }
        "kicked" => {
            let why = message.text("reason");
            Err(format!("kicked from the lobby: {why}"))
        }
        "pong" => {
            let sent = message.payload.get("ts").and_then(Value::as_u64).unwrap_or(0);
            if sent > 0 {
                *ping_ms = (now_millis().saturating_sub(sent)).min(u64::from(u32::MAX)) as u32;
            }
            Ok(true)
        }
        "notice" => {
            (log)(&format!("vicelan: notice {}: {}", message.text("code"), message.text("message")));
            Ok(false)
        }
        _ => Ok(false),
    }
}

fn wait_for(ws: &mut Ws, op: &str, within: Duration) -> Result<Message, String> {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        match ws.next(Duration::from_millis(50))? {
            Some(Event::Text(text)) => {
                let message = Message::parse(&text)?;
                if message.op == op {
                    return Ok(message);
                }
                if let Some((code, why)) = message.error() {
                    return Err(format!("{code}: {why}"));
                }
            }
            Some(Event::Closed) => return Err("the server closed the connection".into()),
            None => {}
        }
    }
    Err(format!("the server did not answer {op}"))
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The last characters of a player uid, for a name the server did not give.
fn short(uid: &str) -> String {
    let tail: String = uid.chars().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect();
    if tail.is_empty() { "player".into() } else { format!("player-{tail}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn world(cfg: Config) -> (Shared, Live, Log) {
        let shared = Shared::new();
        let live = Live::new(std::path::PathBuf::new(), cfg);
        let log: Log = Arc::new(|_| {});
        (shared, live, log)
    }

    #[test]
    fn host_join_and_leave_are_written_into_the_settings() {
        let (shared, live, log) = world(Config::default());
        let before = shared.epoch();
        apply(Command::Host { port: 9000, max_players: 4, code: String::new() }, &shared, &live, &log);
        let cfg = live.config();
        assert!(cfg.enabled);
        assert_eq!((cfg.mode, cfg.port, cfg.max_players), (Mode::Host, 9000, 4));
        assert_eq!(cfg.host_code.len(), 6, "a code is made up");
        assert_ne!(shared.epoch(), before);
        assert_eq!(server_of(&cfg).unwrap(), "127.0.0.1:9000");

        // The code stays the same from one Host to the next.
        let code = cfg.host_code.clone();
        apply(Command::Host { port: 9000, max_players: 4, code: String::new() }, &shared, &live, &log);
        assert_eq!(live.config().host_code, code);

        apply(Command::Join { addr: "192.168.1.20".into(), code: "abc234".into() }, &shared, &live, &log);
        let cfg = live.config();
        assert_eq!((cfg.mode, cfg.join_addr.as_str(), cfg.join_code.as_str()), (Mode::Join, "192.168.1.20:7777", "ABC234"));
        assert_eq!(server_of(&cfg).unwrap(), "192.168.1.20:7777");

        apply(Command::Leave, &shared, &live, &log);
        assert!(!live.config().enabled);
    }

    #[test]
    fn a_join_without_an_address_or_a_code_says_so() {
        let cfg = Config { mode: Mode::Join, ..Config::default() };
        assert!(server_of(&cfg).unwrap_err().contains("address"));
        let cfg = Config { mode: Mode::Join, join_addr: "10.0.0.2:7777".into(), ..Config::default() };
        assert!(server_of(&cfg).unwrap_err().contains("code"));
    }

    /// Two games on one PC: one hosts from its settings, the other joins it by
    /// address and code, and each sees the other walk.
    #[test]
    fn a_host_and_a_client_meet_and_see_each_other() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let start = |cfg: Config| {
            let shared = Arc::new(Shared::new());
            let live = Arc::new(Live::new(std::path::PathBuf::new(), cfg));
            let log: Log = Arc::new(|_| {});
            let (s, l) = (Arc::clone(&shared), Arc::clone(&live));
            std::thread::spawn(move || run(s, l, log));
            shared
        };
        let host = start(Config {
            enabled: true,
            mode: Mode::Host,
            port,
            host_code: "K7XQ2M".into(),
            name: "host".into(),
            ..Config::default()
        });
        let guest = start(Config {
            enabled: true,
            mode: Mode::Join,
            join_addr: format!("127.0.0.1:{port}"),
            join_code: "K7XQ2M".into(),
            name: "guest".into(),
            ..Config::default()
        });
        let here = |p: [f32; 3]| crate::share::Local {
            p,
            h: 0.0,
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
        };
        host.set_local(Some(here([1.0, 2.0, 3.0])));
        guest.set_local(Some(here([4.0, 5.0, 6.0])));

        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline && (host.peers().is_empty() || guest.peers().is_empty()) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let (h, g) = (host.status(), guest.status());
        assert!(h.connected && g.connected, "host: {h:?}\nguest: {g:?}");
        assert_eq!((h.role.as_str(), g.role.as_str()), ("host", "client"));
        assert_eq!((h.code.as_str(), g.code.as_str()), ("K7XQ2M", "K7XQ2M"));
        assert_eq!(host.peers()[0].1.name, "guest");
        assert_eq!(guest.peers()[0].1.p, [1.0, 2.0, 3.0]);

        // Leaving: the client is out, and the host sees it go.
        guest.ask(Command::Leave);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && guest.status().connected {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!guest.status().connected);
        assert!(!guest.status().enabled);
    }

    #[test]
    fn a_rename_keeps_the_session() {
        let (shared, live, log) = world(Config { enabled: true, ..Config::default() });
        apply(Command::Name("moi".into()), &shared, &live, &log);
        let cfg = live.config();
        assert_eq!(cfg.name, "moi");
        assert!(cfg.enabled);
    }

    #[test]
    fn an_error_message_is_an_error() {
        let mut players = Vec::new();
        let mut ping = 0;
        let log: Log = Arc::new(|_| {});
        let shared = Shared::new();
        let err = handle(
            &shared,
            r#"{"v":1,"op":"error","payload":{"code":"lobby_full","message":"plein"}}"#,
            &mut players,
            &mut ping,
            &log,
        );
        assert_eq!(err.unwrap_err(), "lobby_full: plein");
    }

    #[test]
    fn a_state_relay_becomes_a_peer() {
        let shared = Shared::new();
        let mut players = Vec::new();
        let mut ping = 0;
        let log: Log = Arc::new(|_| {});
        let text = r#"{"v":1,"op":"data_relay","payload":{"from":"anon_1","data":{"t":"s","n":"bob","p":[1.0,2.0,3.0],"h":0.5,"hp":200,"a":true}}}"#;
        handle(&shared, text, &mut players, &mut ping, &log).unwrap();
        let peers = shared.peers();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].1.name, "bob");
        assert_eq!(peers[0].1.p, [1.0, 2.0, 3.0]);
    }

    fn relay_of(from: &str, data: &str) -> String {
        format!(r#"{{"v":1,"op":"data_relay","payload":{{"from":"{from}","data":{data}}}}}"#)
    }

    #[test]
    fn the_hosts_world_is_taken_and_a_clients_is_not() {
        let shared = Shared::new();
        let mut players = Vec::new();
        let mut ping = 0;
        let log: Log = Arc::new(|_| {});
        let host = relay_of(
            "anon_host",
            r#"{"t":"s","n":"bob","p":[1.0,2.0,3.0],"h":0.5,"hp":200,"a":true,
                "r":"host","w":{"tm":[21,40],"wt":305419896,"wl":3}}"#,
        );
        handle(&shared, &host, &mut players, &mut ping, &log).unwrap();
        let world = shared.world().expect("the host's world is kept");
        assert_eq!(world.tm, [21, 40]);
        assert_eq!(world.wt, 305_419_896);
        assert_eq!(world.wl, 3);

        let client = relay_of(
            "anon_client",
            r#"{"t":"s","n":"eve","p":[4.0,5.0,6.0],"h":0.0,"hp":200,"a":true,
                "r":"client","w":{"tm":[1,1],"wt":7,"wl":0}}"#,
        );
        handle(&shared, &client, &mut players, &mut ping, &log).unwrap();
        assert_eq!(shared.world().unwrap().tm, [21, 40]); // unchanged
        assert_eq!(shared.peers().len(), 2);
    }

    #[test]
    fn the_hosts_neighbourhood_is_taken_and_a_clients_is_not() {
        let shared = Shared::new();
        let mut players = Vec::new();
        let mut ping = 0;
        let log: Log = Arc::new(|_| {});
        let host = relay_of(
            "anon_host",
            r#"{"t":"e","r":"host","e":[{"m":100,"p":[1,2,3],"h":0.5,"k":1}]}"#,
        );
        handle(&shared, &host, &mut players, &mut ping, &log).unwrap();
        let list = shared.remotes().expect("the host's neighbourhood is kept");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].m, 100);
        assert_eq!(list[0].k, 1);

        shared.clear_remotes();
        let client = relay_of(
            "anon_client",
            r#"{"t":"e","r":"client","e":[{"m":9,"p":[0,0,0],"h":0.0,"k":0}]}"#,
        );
        handle(&shared, &client, &mut players, &mut ping, &log).unwrap();
        assert!(shared.remotes().is_none());
    }

    #[test]
    fn host_story_state_and_hit_reports_are_routed_properly() {
        let shared = Shared::new();
        let mut players = Vec::new();
        let mut ping = 0;
        let log: Log = Arc::new(|_| {});

        let host_story = relay_of(
            "anon_host",
            r#"{"t":"st","r":"host","m":true,"c":true,"o":"Meet at the beach","cv":3,"s":true,"sp":7778}"#,
        );
        handle(&shared, &host_story, &mut players, &mut ping, &log).unwrap();
        let story = shared.story().expect("host story state kept");
        assert!(story.m && story.c && story.s);
        assert_eq!(story.o, "Meet at the beach");
        assert_eq!(story.sp, 7778);

        // Client-originated story state is ignored.
        let cli_story = relay_of(
            "anon_client",
            r#"{"t":"st","r":"client","m":false,"c":false,"o":"Fake"}"#,
        );
        handle(&shared, &cli_story, &mut players, &mut ping, &log).unwrap();
        assert_eq!(shared.story().unwrap().o, "Meet at the beach");

        let hit = relay_of(
            "anon_client",
            r#"{"t":"h","m":"0000000000001234","p":[1.0,2.0,3.0],"w":99,"dm":24,"k":0,"ms":true}"#,
        );
        handle(&shared, &hit, &mut players, &mut ping, &log).unwrap();
        let hits = shared.take_hits_in();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, "anon_client");
        assert_eq!(hits[0].1.m, 0x1234);
        assert_eq!(hits[0].1.dm, 24);
        assert!(hits[0].1.ms);

        let ping_msg = relay_of(
            "anon_client",
            r#"{"t":"pg","n":"bob","p":[10.0,20.0,30.0],"k":1}"#,
        );
        handle(&shared, &ping_msg, &mut players, &mut ping, &log).unwrap();
        let pings = shared.take_pings_in();
        assert_eq!(pings.len(), 1);
        assert_eq!(pings[0].0, "anon_client");
        assert_eq!(pings[0].1.n, "bob");
        assert_eq!(pings[0].1.k, 1);

        let revive_msg = relay_of(
            "anon_host",
            r#"{"t":"rv","n":"alice","target":"anon_client"}"#,
        );
        handle(&shared, &revive_msg, &mut players, &mut ping, &log).unwrap();
        let revives = shared.take_revives_in();
        assert_eq!(revives.len(), 1);
        assert_eq!(revives[0].0, "anon_host");
        assert_eq!(revives[0].1.target, "anon_client");

        let boom_msg = relay_of(
            "anon_host",
            r#"{"t":"x","p":[5.0,6.0,7.0],"ek":2,"sc":1.5}"#,
        );
        handle(&shared, &boom_msg, &mut players, &mut ping, &log).unwrap();
        let booms = shared.take_booms_in();
        assert_eq!(booms.len(), 1);
        assert_eq!(booms[0].0, "anon_host");
        assert_eq!(booms[0].1.ek, 2);
        assert_eq!(booms[0].1.sc, 1.5);
    }
}
