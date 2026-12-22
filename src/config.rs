//! `ViceLAN/settings.ini`, next to the `.asi` (ViceHook's mods folder).
//!
//! The in-game menu writes the session part of it (host or join, the address,
//! the code, the name); the rest is read when the game starts.
//!
//! A plain `key=value` file; `#` and `;` start a comment, `[sections]` are
//! accepted and ignored so the file reads like the other mods' settings.

/// Which side of a session this game is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// It runs the server and opens the lobby the others join.
    #[default]
    Host,
    /// It joins the lobby of another PC.
    Join,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Host => "host",
            Mode::Join => "join",
        }
    }
}

/// Resolution, frame rate, and DCT quality preset for cutscene streaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StreamQuality {
    Low,
    #[default]
    Medium,
    High,
}

impl StreamQuality {
    pub fn as_str(self) -> &'static str {
        match self {
            StreamQuality::Low => "low",
            StreamQuality::Medium => "medium",
            StreamQuality::High => "high",
        }
    }

    pub fn parse(text: &str) -> StreamQuality {
        match text.trim().to_ascii_lowercase().as_str() {
            "low" | "0" => StreamQuality::Low,
            "high" | "2" => StreamQuality::High,
            _ => StreamQuality::Medium,
        }
    }

    pub fn step(self, delta: i32) -> StreamQuality {
        let all = [StreamQuality::Low, StreamQuality::Medium, StreamQuality::High];
        let at = all.iter().position(|&q| q == self).unwrap_or(1) as i32;
        all[(at + delta).rem_euclid(all.len() as i32) as usize]
    }

    pub fn next(self) -> StreamQuality {
        self.step(1)
    }

    /// `(width, height, fps, dct_quality)`.
    pub fn params(self) -> (u32, u32, u32, u8) {
        match self {
            StreamQuality::Low => (640, 360, 24, 55),
            StreamQuality::Medium => (800, 450, 30, 65),
            StreamQuality::High => (960, 540, 40, 75),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// In a session: set by the menu's Host and Join, cleared by Leave.  A game
    /// that starts with it set goes back to the same session on its own.
    pub enabled: bool,
    /// Host or join.
    pub mode: Mode,
    /// The port the server listens on when this game hosts.
    pub port: u16,
    /// The code of the lobby this game hosts.  Kept, so the others can come
    /// back with the same code after the host restarts.  Empty: made up on
    /// the first Host.
    pub host_code: String,
    /// The server to join, `IP:port`.
    pub join_addr: String,
    /// The lobby to join on it.
    pub join_code: String,
    /// The key that opens and closes the menu (a key name, see [`key_code`]).
    pub menu_key: String,
    /// A name to show the other players; empty lets the node invent one.
    pub name: String,
    /// Room size asked for when we create the lobby.
    pub max_players: u32,
    /// State packets per second (1..=30).
    pub sync_hz: u32,
    /// The ped remote players are drawn with: a name or `0x…` key.
    pub ped_model: String,
    /// Draw the status line and the player list.
    pub hud: bool,
    /// The key that shows/hides the HUD status line (`f3` default; `0`: no key).
    pub hud_key: String,
    /// The key held down to show the player list (a key name, see
    /// [`key_code`]).  Empty or `none`: no key.
    pub players_key: String,
    /// Replicate the host's pedestrians and vehicles: the host reads what is
    /// around it and the clients spawn puppets for it.
    pub entities: bool,
    /// How far around the host the replicated entities are, in metres.
    pub ent_radius: f32,
    /// Neighbourhood packets per second (1..=15).
    pub ent_hz: u32,
    /// How many peds and vehicles the host hands out at most (1..=24).  Every
    /// one is a puppet the client makes, tasks and keeps: fewer is lighter.
    pub ent_max: usize,
    /// Whether a client keeps its own pedestrians and traffic.  Off: while the
    /// host's world is being received, the game's own population is held at
    /// zero, so what the client draws is the host's street and not a second
    /// copy of its own.  It comes back the moment the host goes quiet.
    pub local_population: bool,
    /// Whether a replicated pedestrian walks on its own legs: the packet then
    /// sets where it is going and the game plays the gait.
    pub peds_walk: bool,
    /// Seat a driver in every replicated car and let it drive the packet's
    /// route, so the wheels and the engine are the game's.
    pub drivers: bool,
    /// How a remote player's double is given legs while its peer moves.
    /// `0`: carried on the segment, no task (it slides).  `1`: a long walk
    /// task, kept alive by a placement that keeps tasks.  `2`: that, and the
    /// locomotion state forced as well.  `3`: the forced state alone.  `4`:
    /// the walk task alone, the ped put back only when it strays.  `5`: as
    /// `1`, without the velocity the placement is given.  `6`, `7`: as `1`,
    /// with other cells in the walk task.  `8`: the follow order a trainer's
    /// bodyguards are given, after a hidden guide that goes ahead of the
    /// double, which is held on its path.  `9`: the same on its own legs, put
    /// back when it strays.  `10`: the double in the hidden guide's ped group,
    /// on its own legs.  `11`: automatic: `1`, or where the game refuses it the
    /// first of `15`, `13`, `3`, `12`, `9` that shows a walk, or `0` when none does.
    /// `12`: as `9`, pushed onto its path instead of put back.  `13`: the
    /// forced state, pushed onto its path instead of held on it.  `14`: as
    /// `12`, nudged only once its legs are up to its peer's speed.  `15`: as
    /// `14`, on one order at a sprint: its guide's distance sets its gait.
    /// `16`: as `15`, put into its run or sprint once as it sets off.
    pub gait: u8,
    /// Whether a player off the ground (flying in a noclip, on a
    /// ladder, swimming) has its double placed where it is, frame by frame,
    /// instead of walked after it.
    pub in_air: bool,
    /// The legs test: a double of the mod's own walks, runs and sprints in
    /// front of the player, with no lobby, while the ways of giving it legs
    /// are tried in turn, after a probe of which movement orders the game
    /// takes.  `1`: the guided ways (`gait` 16, 15, 14) and the automatic way.
    /// `2`: those, then the forced state held, the guided ways of the first
    /// runs, the carried double and the walk orders.
    pub legs_test: u8,
    /// Enable Story Co-op mode (host drives story, client follows missions,
    /// HUD objectives, blips, shared vehicles, and cutscene streaming).
    pub story_coop: bool,
    /// Maximum entities replicated during Story Co-op (4..=64).
    pub story_ent_max: usize,
    /// Automatically teleport client to host / board host vehicle after a cutscene
    /// or when a mission starts far away.
    pub story_auto_rally: bool,
    /// Mute client's local game audio while watching the host's cutscene stream.
    pub story_mute_client: bool,
    /// Stream host cutscene video and audio to connected clients.
    pub stream_cutscenes: bool,
    /// Stream host mission dialogue audio while scripted conversations play.
    pub stream_dialogue_audio: bool,
    /// TCP port for the binary cutscene stream (`0`: `port + 1`, else `1024..=65535`).
    pub stream_port: u16,
    /// Resolution, frame rate, and DCT quality preset for cutscene streaming.
    pub stream_quality: StreamQuality,
    /// Key for the host to manually toggle cutscene streaming (`end`).
    pub cutscene_key: String,
    /// Key for the client to rally to the host or board the host's car (`f12`).
    pub rally_key: String,
    /// Auto-pair client as the complementary protagonist (Jason/Lucia) and sync outfits.
    pub story_auto_partner: bool,
    /// Enable co-op downed/revive bleedout system instead of instant death.
    pub story_revive: bool,
    /// Share host mission cash rewards and held weapon/ammo with clients.
    pub story_share_rewards: bool,
    /// Draw 3D nametags, health bars, and tactical pings in world space.
    pub story_nametags: bool,
    /// Replicate nearby mission objects/props from the host (up to 8).
    pub story_sync_props: bool,
    /// Key to drop a tactical world ping (`b` default).
    pub ping_key: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            enabled: false,
            mode: Mode::Host,
            port: DEFAULT_PORT,
            host_code: String::new(),
            join_addr: String::new(),
            join_code: String::new(),
            menu_key: "f2".into(),
            name: String::new(),
            max_players: 8,
            sync_hz: 20,
            ped_model: "player_story000_00".into(),
            hud: true,
            hud_key: "f3".into(),
            players_key: "alt".into(),
            entities: true,
            ent_radius: 110.0,
            ent_hz: 6,
            ent_max: 8,
            local_population: false,
            peds_walk: true,
            drivers: true,
            in_air: true,
            gait: 1,
            legs_test: 0,
            story_coop: true,
            story_ent_max: 40,
            story_auto_rally: true,
            story_mute_client: true,
            stream_cutscenes: true,
            stream_dialogue_audio: true,
            stream_port: 0,
            stream_quality: StreamQuality::Medium,
            cutscene_key: "end".into(),
            rally_key: "f12".into(),
            story_auto_partner: true,
            story_revive: true,
            story_share_rewards: true,
            story_nametags: true,
            story_sync_props: true,
            ping_key: "b".into(),
        }
    }
}

/// The port a server listens on unless told otherwise.
pub const DEFAULT_PORT: u16 = 7777;

/// `IP:port` as typed: `http://` and any path are dropped, the port defaults
/// to 7777, and anything with a space or a quote is not a host at all.
pub fn clean_host(text: &str) -> String {
    let t = text.trim();
    let t = t.strip_prefix("http://").or_else(|| t.strip_prefix("ws://")).unwrap_or(t);
    let t = t.split('/').next().unwrap_or("").trim();
    if t.is_empty() || t.chars().any(|c| !(c.is_ascii_alphanumeric() || ".-:_".contains(c))) {
        return String::new();
    }
    if t.contains(':') { t.to_string() } else { format!("{t}:{DEFAULT_PORT}") }
}

/// A lobby code as typed: letters and digits, upper case, six of them; `None`
/// when it is not one.
pub fn clean_code(text: &str) -> Option<String> {
    let code: String = text
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (code.len() == 6).then_some(code)
}

/// Names the lobby takes: 2 to 20 of `A-Z a-z 0-9 _ . -`.
pub fn valid_name(name: &str) -> bool {
    let len = name.chars().count();
    (2..=20).contains(&len)
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn on(value: &str) -> bool {
    !matches!(value.to_ascii_lowercase().as_str(), "0" | "off" | "no" | "false" | "")
}

impl Config {
    pub fn parse(text: &str) -> Config {
        let mut cfg = Config::default();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') || line.starts_with('[') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else { continue };
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim().trim_matches('"').trim();
            match key.as_str() {
                "enabled" | "on" => cfg.enabled = on(value),
                "mode" => {
                    cfg.mode = if value.eq_ignore_ascii_case("join") { Mode::Join } else { Mode::Host }
                }
                "port" | "lan_port" => {
                    if let Ok(n) = value.parse::<u16>()
                        && n >= 1024
                    {
                        cfg.port = n;
                    }
                }
                "host_code" => cfg.host_code = clean_code(value).unwrap_or_default(),
                "join_addr" => cfg.join_addr = clean_host(value),
                "join_code" => cfg.join_code = clean_code(value).unwrap_or_default(),
                "menu_key" => cfg.menu_key = value.to_ascii_lowercase(),
                // The keys of the first LAN builds.
                "lan_host" if !value.starts_with("127.0.0.1") => cfg.join_addr = clean_host(value),
                "lobby_code" => cfg.join_code = clean_code(value).unwrap_or_default(),
                "lan_serve" => cfg.mode = if on(value) { Mode::Host } else { Mode::Join },
                "name" | "username" => cfg.name = value.chars().take(20).collect(),
                "max_players" => {
                    if let Ok(n) = value.parse::<u32>() {
                        cfg.max_players = n.clamp(1, 64);
                    }
                }
                "sync_hz" => {
                    if let Ok(n) = value.parse::<u32>() {
                        cfg.sync_hz = n.clamp(1, 30);
                    }
                }
                "ped_model" if !value.is_empty() => cfg.ped_model = value.into(),
                "hud" => cfg.hud = on(value),
                "hud_key" => cfg.hud_key = value.to_ascii_lowercase(),
                "players_key" | "list_key" | "scoreboard_key" => {
                    cfg.players_key = value.to_ascii_lowercase()
                }
                "entities" | "sync_entities" => {
                    cfg.entities = on(value)
                }
                "ent_radius" => {
                    if let Ok(n) = value.parse::<f32>() {
                        cfg.ent_radius = n.clamp(20.0, 300.0);
                    }
                }
                "ent_max" => {
                    if let Ok(n) = value.parse::<usize>() {
                        cfg.ent_max = n.clamp(1, 24);
                    }
                }
                "ent_hz" => {
                    if let Ok(n) = value.parse::<u32>() {
                        cfg.ent_hz = n.clamp(1, 15);
                    }
                }
                "local_population" | "own_city" => {
                    cfg.local_population =
                        on(value)
                }
                "peds_walk" | "walk" => {
                    cfg.peds_walk = on(value)
                }
                "drivers" | "driver" => {
                    cfg.drivers = on(value)
                }
                "gait" | "puppet_gait" => {
                    if let Ok(n) = value.parse::<u8>() {
                        cfg.gait = if n <= crate::legs::LAST_GAIT { n } else { crate::legs::AUTO };
                    }
                }
                "in_air" | "aloft" => {
                    cfg.in_air = on(value)
                }
                "legs_test" => {
                    if let Ok(n) = value.parse::<u8>() {
                        cfg.legs_test = n.min(2);
                    }
                }
                "story_coop" | "story" => cfg.story_coop = on(value),
                "story_ent_max" => {
                    if let Ok(n) = value.parse::<usize>() {
                        cfg.story_ent_max = n.clamp(4, 64);
                    }
                }
                "story_auto_rally" | "auto_rally" => cfg.story_auto_rally = on(value),
                "story_mute_client" | "mute_client" => cfg.story_mute_client = on(value),
                "stream_cutscenes" => cfg.stream_cutscenes = on(value),
                "stream_dialogue_audio" | "dialogue_audio" => cfg.stream_dialogue_audio = on(value),
                "stream_port" => {
                    if let Ok(n) = value.parse::<u16>() {
                        cfg.stream_port = if n == 0 {
                            0
                        } else if n >= 1024 {
                            n
                        } else {
                            0
                        };
                    }
                }
                "stream_quality" => cfg.stream_quality = StreamQuality::parse(value),
                "cutscene_key" => cfg.cutscene_key = value.to_ascii_lowercase(),
                "rally_key" => cfg.rally_key = value.to_ascii_lowercase(),
                "story_auto_partner" | "auto_partner" => cfg.story_auto_partner = on(value),
                "story_revive" | "revive" => cfg.story_revive = on(value),
                "story_share_rewards" | "share_rewards" => cfg.story_share_rewards = on(value),
                "story_nametags" | "nametags" => cfg.story_nametags = on(value),
                "story_sync_props" | "sync_props" => cfg.story_sync_props = on(value),
                "ping_key" => cfg.ping_key = value.to_ascii_lowercase(),
                _ => {}
            }
        }
        cfg
    }

    /// TCP port used for the cutscene video/audio stream.
    /// `0` selects `port + 1` (falling back to `7778` if `port == 65535`).
    pub fn effective_stream_port(&self) -> u16 {
        if self.stream_port >= 1024 {
            self.stream_port
        } else if self.port < 65535 {
            self.port + 1
        } else {
            7778
        }
    }

    /// The file written on first run, with every setting and what it does.
    pub fn default_text() -> String {
        Config::default().to_text()
    }

    /// This configuration, written the way the file reads: every setting, with
    /// what it does.  The menu saves through this, so the file it leaves behind
    /// is the same one the mod documents.
    pub fn to_text(&self) -> String {
        let c = self;
        format!(
            "# ViceLAN - settings.  The menu (F2 in game) writes the first part;\n\
             # the rest is read when the game starts.  Default keys avoid\n\
             # VODKA's F5-F10 hotkeys (every key can be remapped here).\n\
             \n\
             # 1: in a session, which the game goes back to when it starts.  The\n\
             # menu's Host and Join set it, Leave clears it.\n\
             enabled={}\n\
             # host: this game runs the server and the lobby.  join: it joins\n\
             # another PC's.\n\
             mode={}\n\
             # The port the server listens on when this game hosts (1024-65535).\n\
             port={}\n\
             # The code of the lobby this game hosts (6 letters or digits), kept\n\
             # so the others come back with the same one.  Empty: made up.\n\
             host_code={}\n\
             # The server to join (IP:port) and the lobby code on it.\n\
             join_addr={}\n\
             join_code={}\n\
             # The key that opens the menu: f1-f24, a letter, a digit, or 0x..\n\
             menu_key={}\n\
             # Shown to the other players (2-20 characters, A-Z a-z 0-9 _ . -).\n\
             # Empty: the server picks one.\n\
             name={}\n\
             # Most players in the lobby this game hosts (1-64).\n\
             max_players={}\n\
             # Position updates per second (1-30).\n\
             sync_hz={}\n\
             # The ped remote players are drawn with (a model name or a 0x key).\n\
             # The default is the protagonist, so a remote player looks like Jason\n\
             # or Lucia; any name from a ped list works too.\n\
             ped_model={}\n\
             # The status line at the top of the screen (hud_key hides/shows it).\n\
             hud={}\n\
             # Key that shows/hides the status line (f3 by default; 0: no key).\n\
             hud_key={}\n\
             # The key held down to show the player list: alt, tab, shift,\n\
             # ctrl, f1-f12, a letter, a digit, or 0x.. for any other virtual\n\
             # key.  Let go and it goes away.  0: no key.\n\
             players_key={}\n\
             # Replicate the host's pedestrians and vehicles: the host reads what\n\
             # is around it and the clients spawn puppets for them.  0: only the\n\
             # players and the world state cross over.\n\
             entities={}\n\
             # How far around the host that neighbourhood is, in metres (20-300).\n\
             ent_radius={}\n\
             # Neighbourhood packets per second (1-15).\n\
             ent_hz={}\n\
             # At most this many peds and cars handed out (1-24): each one is a\n\
             # puppet the client makes and keeps, so fewer is lighter.\n\
             ent_max={}\n\
             # A client's own pedestrians and traffic: 1 keeps its own city (so\n\
             # the host's entities can be seen twice), 0 empties it while the\n\
             # host's world is coming in, so the street is the host's.\n\
             local_population={}\n\
             # Replicated pedestrians walk on their own legs and every\n\
             # replicated car gets a driver who drives it, instead of both being\n\
             # carried from packet to packet.  0: carried, no tasks.\n\
             peds_walk={}\n\
             drivers={}\n\
             # A remote player's legs.  0: the double is carried and slides.\n\
             # 1: it is given a long walk task and placed without losing it.\n\
             # 2: the same, with the locomotion state forced too.  3: the\n\
             # forced state alone.  4: the walk task alone, put back when it\n\
             # strays.  5: as 1, without the push.  6: as 1, with the street\n\
             # walk's own task cells.  7: as 1, with the first patches' cells.\n\
             # 8: it follows a hidden guide that goes ahead of it, on the order\n\
             # trainer bodyguards follow you on, and is held on its path.\n\
             # 9: the same on its own legs, put back when it strays.  10: it is\n\
             # in the hidden guide's ped group, on its own legs.  11: automatic:\n\
             # 1, or where the game refuses its walk order the first of 15, 13, 3,\n\
             # 12 and 9 that shows a walk (0 if none does).  12: as 9, pushed\n\
             # onto its path instead of put back.  13: the forced state, pushed\n\
             # onto its path instead of held on it.  14: as 12, nudged only\n\
             # once its legs are up to its peer's speed.  15: as 14, on one\n\
             # order at a sprint: its guide's distance sets its gait.  16: as\n\
             # 15, put into its run or sprint once as it sets off.\n\
             gait={}\n\
             # A player off the ground (flying in a noclip, on a\n\
             # ladder, swimming) has its double placed where it is on every\n\
             # frame, and back on its legs when it lands.  0: it is walked\n\
             # after in the air too, as before.\n\
             in_air={}\n\
             # The legs test, for one player and no lobby: 1 first tries a few\n\
             # movement orders on two doubles of the mod's own (and one on a\n\
             # pedestrian), then makes them walk, run and sprint in front of\n\
             # you while gaits 16, 15, 14 and 11 are tried in turn, and writes\n\
             # what the engine makes of each to ViceLAN\\legs-test.log.  2 adds\n\
             # gaits 12, 13, 3, 9, 0, 8, 10 and walk orders 1, 4, 5, 2, 6 after\n\
             # them.  Read when the game starts.\n\
             legs_test={}\n\
             # ---- Story Co-op ----\n\
             # 1: host drives missions/cutscenes/HUD objectives/blips; client\n\
             # pauses local story flow and follows the host.\n\
             story_coop={}\n\
             # Most peds and vehicles shared during Story Co-op (4-64).\n\
             story_ent_max={}\n\
             # 1: teleport client next to host (or into host vehicle) after a\n\
             # cutscene or when a mission starts far away.\n\
             story_auto_rally={}\n\
             # 1: mute the client's local game audio during the host's cutscene.\n\
             story_mute_client={}\n\
             # 1: stream host cutscene video and audio to clients.\n\
             stream_cutscenes={}\n\
             # 1: stream host mission dialogue audio during scripted speech.\n\
             stream_dialogue_audio={}\n\
             # TCP port for the cutscene stream (0: port+1, else 1024-65535).\n\
             stream_port={}\n\
             # Cutscene stream quality preset: low, medium or high.\n\
             stream_quality={}\n\
             # Host key to manually toggle cutscene streaming.\n\
             cutscene_key={}\n\
             # Client key to rally to the host or board the host's car.\n\
             rally_key={}\n\
             # 1: auto-pair client as Jason/Lucia partner and sync outfits.\n\
             story_auto_partner={}\n\
             # 1: co-op downed/revive bleedout system instead of instant death.\n\
             story_revive={}\n\
             # 1: share host mission cash rewards and held weapon/ammo.\n\
             story_share_rewards={}\n\
             # 1: draw 3D nametags, health bars, and tactical pings.\n\
             story_nametags={}\n\
             # 1: replicate nearby mission objects/props from the host (max 8).\n\
             story_sync_props={}\n\
             # Key to drop a tactical world ping.\n\
             ping_key={}\n\
",
            if c.enabled { 1 } else { 0 },
            c.mode.as_str(),
            c.port,
            c.host_code,
            c.join_addr,
            c.join_code,
            c.menu_key,
            c.name,
            c.max_players,
            c.sync_hz,
            c.ped_model,
            if c.hud { 1 } else { 0 },
            c.hud_key,
            c.players_key,
            if c.entities { 1 } else { 0 },
            c.ent_radius,
            c.ent_hz,
            c.ent_max,
            if c.local_population { 1 } else { 0 },
            if c.peds_walk { 1 } else { 0 },
            if c.drivers { 1 } else { 0 },
            c.gait,
            if c.in_air { 1 } else { 0 },
            c.legs_test,
            if c.story_coop { 1 } else { 0 },
            c.story_ent_max,
            if c.story_auto_rally { 1 } else { 0 },
            if c.story_mute_client { 1 } else { 0 },
            if c.stream_cutscenes { 1 } else { 0 },
            if c.stream_dialogue_audio { 1 } else { 0 },
            c.stream_port,
            c.stream_quality.as_str(),
            c.cutscene_key,
            c.rally_key,
            if c.story_auto_partner { 1 } else { 0 },
            if c.story_revive { 1 } else { 0 },
            if c.story_share_rewards { 1 } else { 0 },
            if c.story_nametags { 1 } else { 0 },
            if c.story_sync_props { 1 } else { 0 },
            c.ping_key,
        )
    }
}

/// The virtual-key code of a key name, for the keys a setting may name:
/// `alt`, `tab`, `shift`, `ctrl`, `f1`..`f24`, the arrows, a single letter or
/// digit, or `0x..` for any other key.  `0` means no key at all.
pub fn key_code(name: &str) -> u32 {
    let name = name.trim().to_ascii_lowercase();
    let named = match name.as_str() {
        "alt" | "menu" => 0x12,
        "shift" => 0x10,
        "ctrl" | "control" => 0x11,
        "tab" => 0x09,
        "space" => 0x20,
        "enter" | "return" => 0x0D,
        "backspace" => 0x08,
        "esc" | "escape" => 0x1B,
        "capslock" | "caps" => 0x14,
        "insert" | "ins" => 0x2D,
        "delete" | "del" => 0x2E,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "up" => 0x26,
        "down" => 0x28,
        "left" => 0x25,
        "right" => 0x27,
        "pause" => 0x13,
        "numlock" => 0x90,
        _ => 0,
    };
    if named != 0 {
        return named;
    }
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if c.is_ascii_alphabetic() {
            return c.to_ascii_uppercase() as u32;
        }
        if c.is_ascii_digit() && c != '0' {
            return c as u32;
        }
    }
    if let Some(function) = name.strip_prefix('f')
        && let Ok(n) = function.parse::<u32>()
        && (1..=24).contains(&n)
    {
        return 0x70 + n - 1;
    }
    if let Some(hex) = name.strip_prefix("0x")
        && let Ok(code) = u32::from_str_radix(hex, 16)
        && (1..=0xFF).contains(&code)
    {
        return code;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_is_read_and_written_back() {
        let c = Config::parse("enabled=1\nmode=join\njoin_addr=192.168.1.20\njoin_code=abc-234\nport=9000\n");
        assert!(c.enabled);
        assert_eq!(c.mode, Mode::Join);
        assert_eq!(c.join_addr, "192.168.1.20:7777");
        assert_eq!(c.join_code, "ABC234");
        assert_eq!(c.port, 9000);
        assert_eq!(Config::parse(&c.to_text()), c);
        assert_eq!(Config::parse("port=80\n").port, DEFAULT_PORT);
        assert_eq!(Config::parse("host_code=abc\n").host_code, "");
        assert_eq!(clean_host("http://10.0.0.5:8000/ws"), "10.0.0.5:8000");
        assert_eq!(clean_host("bad host"), "");
        assert_eq!(clean_code(" k7x-q2m "), Some("K7XQ2M".into()));
        assert_eq!(clean_code("ABC"), None);
    }

    #[test]
    fn the_first_lan_builds_files_still_read() {
        let c = Config::parse("lan_host=10.0.0.9:7777\nlobby_code=xyz789\nlan_serve=0\nlan_port=9001\n");
        assert_eq!((c.mode, c.join_addr.as_str(), c.join_code.as_str()), (Mode::Join, "10.0.0.9:7777", "XYZ789"));
        assert_eq!(c.port, 9001);
        // The host's own loopback address is not a server to join.
        assert_eq!(Config::parse("lan_host=127.0.0.1:7777\n").join_addr, "");
    }

    #[test]
    fn the_defaults_host_on_7777_and_stay_out() {
        let c = Config::default();
        assert!(!c.enabled);
        assert_eq!((c.mode, c.port, c.menu_key.as_str()), (Mode::Host, 7777, "f2"));
        assert_eq!((c.hud_key.as_str(), c.cutscene_key.as_str(), c.rally_key.as_str()), ("f3", "end", "f12"));
        assert_eq!(c.sync_hz, 20);
    }

    #[test]
    fn values_are_read_and_clamped() {
        let c = Config::parse(
            "[multi]\nmax_players=999\nsync_hz=0\nped_model=0x6B13B6B43F959856\nhud=off\nname=VeryLongName0123456789\n",
        );
        assert_eq!(c.max_players, 64);
        assert_eq!(c.sync_hz, 1);
        assert_eq!(c.ped_model, "0x6B13B6B43F959856");
        assert!(!c.hud);
        assert!(!c.enabled); // no line for it: off
        assert_eq!(c.name.chars().count(), 20);
        assert!(valid_name("moi") && !valid_name("m") && !valid_name("a b"));
    }

    #[test]
    fn a_session_can_be_switched_off() {
        assert!(!Config::parse("enabled=0\n").enabled);
        assert!(!Config::parse("enabled=off\n").enabled);
        assert!(Config::parse("enabled=1\n").enabled);
    }

    #[test]
    fn the_neighbourhood_is_read_and_clamped() {
        let c = Config::parse("entities=0\nent_radius=9999\nent_hz=0\n");
        assert!(!c.entities);
        assert_eq!(c.ent_radius, 300.0);
        assert_eq!(c.ent_hz, 1);
        let c = Config::parse("ent_radius=5\nent_hz=99\n");
        assert_eq!(c.ent_radius, 20.0);
        assert_eq!(c.ent_hz, 15);
        assert!(Config::default().entities);
        assert!(!Config::default().local_population); // the host's city, not two
        assert!(Config::parse("local_population=1\n").local_population);
        assert!(!Config::parse("local_population=off\n").local_population);
    }

    #[test]
    fn the_puppets_move_themselves_unless_told_otherwise() {
        let c = Config::default();
        assert!(c.peds_walk);
        assert!(c.drivers);
        let c = Config::parse("peds_walk=0\ndrivers=off\n");
        assert!(!c.peds_walk);
        assert!(!c.drivers);
        assert!(Config::parse("walk=1\ndriver=1\n").peds_walk);
        // A double placed for a player in the air: on unless switched off,
        // and kept as set when the settings are written again.
        assert!(Config::default().in_air);
        assert!(!Config::parse("in_air=0\n").in_air);
        assert!(!Config::parse("aloft=off\n").in_air);
        assert!(Config::parse("in_air=1\n").in_air);
        assert!(!Config::parse(&Config::parse("in_air=0\n").to_text()).in_air);
        assert!(Config::parse(&Config::default().to_text()).in_air);
        // A double walks on a task unless the file says otherwise.
        assert_eq!(Config::default().gait, 1);
        assert_eq!(Config::parse("gait=0\n").gait, 0);
        assert_eq!(Config::parse("gait=2\n").gait, 2);
        assert_eq!(Config::parse("puppet_gait=9\n").gait, 9);
        assert_eq!(Config::parse("gait=10\n").gait, 10);
        assert_eq!(Config::parse("gait=11\n").gait, 11);
        assert_eq!(Config::parse("gait=12\n").gait, 12);
        assert_eq!(Config::parse("gait=13\n").gait, 13);
        assert_eq!(Config::parse("gait=14\n").gait, 14);
        assert_eq!(Config::parse("gait=15\n").gait, 15);
        assert_eq!(Config::parse("gait=16\n").gait, 16);
        assert_eq!(Config::parse("gait=17\n").gait, 11);
        assert_eq!(Config::parse("gait=99\n").gait, 11);
        // The legs test is off unless the file turns it on.
        assert_eq!(Config::default().legs_test, 0);
        assert_eq!(Config::parse("legs_test=1\n").legs_test, 1);
        assert_eq!(Config::parse("legs_test=7\n").legs_test, 2);
        assert_eq!(Config::parse("legs_test=0\n").legs_test, 0);
        // What the menu writes back keeps both.
        let kept = Config::parse(&Config::parse("gait=4\nlegs_test=2\n").to_text());
        assert_eq!((kept.gait, kept.legs_test), (4, 2));
        assert_eq!(Config::parse("gait=walk\n").gait, 1);
    }

    #[test]
    fn a_key_name_becomes_a_virtual_key() {
        assert_eq!(key_code("alt"), 0x12);
        assert_eq!(key_code(" ALT "), 0x12);
        assert_eq!(key_code("menu"), 0x12);
        assert_eq!(key_code("tab"), 0x09);
        assert_eq!(key_code("f8"), 0x77);
        assert_eq!(key_code("f12"), 0x7B);
        assert_eq!(key_code("p"), 0x50);
        assert_eq!(key_code("7"), 0x37);
        assert_eq!(key_code("0x4B"), 0x4B);
        assert_eq!(key_code("nonesuch"), 0);
        assert_eq!(key_code(""), 0);
        assert_eq!(Config::default().players_key, "alt");
        assert_eq!(Config::parse("players_key=TAB\n").players_key, "tab");
    }

    #[test]
    fn the_written_file_reads_back_as_the_defaults() {
        assert_eq!(Config::parse(&Config::default_text()), Config::default());
    }

    #[test]
    fn a_saved_file_keeps_the_session_and_the_name() {
        let cfg = Config {
            enabled: true,
            mode: Mode::Host,
            host_code: "K7XQ2M".into(),
            name: "moi".into(),
            ..Config::default()
        };
        assert_eq!(Config::parse(&cfg.to_text()), cfg);
    }

    #[test]
    fn story_coop_settings_parse_clamp_and_round_trip() {
        let defaults = Config::default();
        assert!(defaults.story_coop);
        assert_eq!(defaults.story_ent_max, 40);
        assert_eq!(defaults.effective_stream_port(), 7778);
        assert_eq!(defaults.stream_quality, StreamQuality::Medium);
        assert!(defaults.story_auto_partner);
        assert!(defaults.story_revive);
        assert!(defaults.story_share_rewards);
        assert!(defaults.story_nametags);
        assert!(defaults.story_sync_props);
        assert_eq!(defaults.ping_key, "b");

        let c = Config::parse(
            "hud_key=F1\nstory_coop=0\nstory_ent_max=99\nstory_auto_rally=off\nstory_mute_client=0\n\
             stream_cutscenes=0\nstream_dialogue_audio=off\nstream_port=9100\n\
             stream_quality=high\ncutscene_key=F11\nrally_key=F12\n\
             story_auto_partner=0\nstory_revive=off\nstory_share_rewards=0\n\
             story_nametags=off\nstory_sync_props=0\nping_key=G\n",
        );
        assert_eq!(c.hud_key, "f1");
        assert!(!c.story_coop);
        assert_eq!(c.story_ent_max, 64);
        assert!(!c.story_auto_rally);
        assert!(!c.story_mute_client);
        assert!(!c.stream_cutscenes);
        assert!(!c.stream_dialogue_audio);
        assert_eq!(c.stream_port, 9100);
        assert_eq!(c.effective_stream_port(), 9100);
        assert_eq!(c.stream_quality, StreamQuality::High);
        assert_eq!(c.cutscene_key, "f11");
        assert_eq!(c.rally_key, "f12");
        assert!(!c.story_auto_partner);
        assert!(!c.story_revive);
        assert!(!c.story_share_rewards);
        assert!(!c.story_nametags);
        assert!(!c.story_sync_props);
        assert_eq!(c.ping_key, "g");
        assert_eq!(Config::parse(&c.to_text()), c);

        let clamped = Config::parse("story_ent_max=1\nport=65535\nstream_port=80\nstream_quality=low\n");
        assert_eq!(clamped.story_ent_max, 4);
        assert_eq!(clamped.effective_stream_port(), 7778);
        assert_eq!(clamped.stream_quality, StreamQuality::Low);
        assert_eq!(StreamQuality::Low.step(-1), StreamQuality::High);
        assert_eq!(StreamQuality::High.next(), StreamQuality::Low);
    }

    /// `settings.example.ini` is the file the mod writes on its first start.
    /// `VICELAN_WRITE_EXAMPLE=1 cargo test` writes it again after a change.
    #[test]
    fn the_example_file_is_the_one_the_mod_writes() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/settings.example.ini");
        if std::env::var_os("VICELAN_WRITE_EXAMPLE").is_some() {
            std::fs::write(path, Config::default_text()).unwrap();
        }
        let text = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        assert_eq!(text, Config::default_text(), "run VICELAN_WRITE_EXAMPLE=1 cargo test");
    }
}
