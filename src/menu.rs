//! The mod's own menu: a panel drawn over the game and driven by the keyboard.
//!
//! This file is the whole menu and knows nothing of the game: keys go in
//! ([`Input`]), what to do comes out ([`Action`]) and so does what to draw
//! ([`Draw`]: boxes and lines of text in screen fractions, `0..1` both ways).
//! [`crate::game`] feeds it from ViceHook's keyboard handler, carries out the
//! actions and paints the list, once a frame.
//!
//! Four tabs:
//!
//! * **Host**: name, port, room size, lobby code, then *Host a game*.  While
//!   hosting, the address and the code to give the others, and *Stop*.
//! * **Join**: name, the host's address, the lobby code, then *Join*.
//! * **Players**: who is in the lobby.
//! * **Options**: the status line and the host's street.

use crate::config::{self, Config, Mode};
use crate::share::Status;

/// The virtual-key codes the menu reads.
pub mod vk {
    pub const BACK: u32 = 0x08;
    pub const TAB: u32 = 0x09;
    pub const ENTER: u32 = 0x0D;
    pub const ESC: u32 = 0x1B;
    pub const SPACE: u32 = 0x20;
    pub const PRIOR: u32 = 0x21;
    pub const NEXT: u32 = 0x22;
    pub const LEFT: u32 = 0x25;
    pub const UP: u32 = 0x26;
    pub const RIGHT: u32 = 0x27;
    pub const DOWN: u32 = 0x28;
    pub const E: u32 = 0x45;
    pub const Q: u32 = 0x51;
    pub const V: u32 = 0x56;
    pub const NUMPAD0: u32 = 0x60;
    pub const DECIMAL: u32 = 0x6E;
    pub const OEM_PERIOD: u32 = 0xBE;
}

/// The palette.  ViceHook takes colours as `0xRRGGBBAA`.
pub mod ink {
    pub const PANEL: u32 = 0x0A0D14EE;
    pub const HEADER: u32 = 0x121826FF;
    pub const FIELD: u32 = 0x00000099;
    pub const LINE: u32 = 0xFFFFFF1A;
    pub const SEL: u32 = 0x4C9DFF2E;
    pub const ACCENT: u32 = 0x4C9DFFFF;
    pub const BUTTON: u32 = 0x4C9DFF40;
    pub const BUTTON_HOT: u32 = 0x4C9DFFE6;
    pub const DANGER: u32 = 0xFF6E6E40;
    pub const DANGER_HOT: u32 = 0xFF6E6EE6;
    pub const ON_HOT: u32 = 0x0A0D14FF;
    pub const TEXT: u32 = 0xE9EEF7FF;
    pub const DIM: u32 = 0x98A2B4FF;
    pub const MUTED: u32 = 0x5E6980FF;
    pub const OK: u32 = 0x54D68AFF;
    pub const WARN: u32 = 0xFFB65CFF;
    pub const BAD: u32 = 0xFF6E6EFF;
}

/// One key press, or a paste.
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// `ch` is what the keyboard layout makes of the key, when it makes a
    /// character; `repeat` is a key held down and repeating.
    Key { vk: u32, ch: Option<char>, ctrl: bool, shift: bool, repeat: bool },
    /// Ctrl+V: the clipboard's text.
    Paste(String),
}

/// What the menu asks the game to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Host { port: u16, max_players: u32, code: String },
    Join { addr: String, code: String },
    Leave,
    Name(String),
    Hud(bool),
    Entities(bool),
    EntMax(usize),
    StoryCoop(bool),
    StreamCutscenes(bool),
    StreamDialogueAudio(bool),
    StreamQuality(config::StreamQuality),
    StoryAutoRally(bool),
    StoryEntMax(usize),
    StoryAutoPartner(bool),
    StoryRevive(bool),
    StoryShareRewards(bool),
    StoryNametags(bool),
    StorySyncProps(bool),
    SyncHostLoadout,
    ToggleForceCutscene,
    RallyToHost,
    BoardHostVehicle,
    /// Put this text on the clipboard.
    Copy(String),
}

/// One thing to paint, in screen fractions.  `align` is ViceHook's: `0` left,
/// `1` centre, `2` right.
#[derive(Debug, Clone, PartialEq)]
pub enum Draw {
    Rect { x: f32, y: f32, w: f32, h: f32, rgba: u32 },
    Text { text: String, x: f32, y: f32, size: f32, rgba: u32, align: i32 },
}

/// What the menu shows, read once a frame.
pub struct View<'a> {
    pub status: &'a Status,
    pub cfg: &'a Config,
    /// The other players' names.
    pub peers: &'a [String],
    /// Whether the status line is on.
    pub hud: bool,
    /// Whether the host has manually forced cutscene streaming ON (End).
    pub force_cutscene: bool,
    /// A clock in milliseconds: the caret blinks and notes fade on it.
    pub ms: u64,
}

impl View<'_> {
    fn hosting(&self) -> bool {
        self.status.enabled && self.cfg.mode == Mode::Host
    }

    fn joined(&self) -> bool {
        self.status.enabled && self.cfg.mode == Mode::Join
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Host,
    Join,
    Story,
    Players,
    Options,
}

const TABS: [Tab; 5] = [Tab::Host, Tab::Join, Tab::Story, Tab::Players, Tab::Options];

impl Tab {
    fn label(self) -> &'static str {
        match self {
            Tab::Host => "HOST",
            Tab::Join => "JOIN",
            Tab::Story => "STORY",
            Tab::Players => "PLAYERS",
            Tab::Options => "OPTIONS",
        }
    }
}

/// The lines that are typed into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Name,
    Port,
    HostCode,
    Addr,
    JoinCode,
}

impl Field {
    fn cap(self) -> usize {
        match self {
            Field::Name => 20,
            Field::Port => 5,
            Field::HostCode | Field::JoinCode => 6,
            Field::Addr => 40,
        }
    }

    fn takes(self, c: char) -> bool {
        match self {
            Field::Name => c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'),
            Field::Port => c.is_ascii_digit(),
            Field::HostCode | Field::JoinCode => c.is_ascii_alphanumeric(),
            Field::Addr => c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-'),
        }
    }

    fn is_code(self) -> bool {
        matches!(self, Field::HostCode | Field::JoinCode)
    }
}

/// The character a key types into `field`, if any.  The layout's character
/// comes first; where it is not one the field takes, the key's own meaning is
/// tried, so the top row of an AZERTY keyboard types digits without Shift and
/// its `;.` key types the dot of an address.
fn accept(field: Field, ch: Option<char>, vk: u32, shift: bool) -> Option<char> {
    let fix = |c: char| if field.is_code() { c.to_ascii_uppercase() } else { c };
    if let Some(c) = ch.filter(|&c| field.takes(c)) {
        return Some(fix(c));
    }
    let fallback = match vk {
        0x30..=0x39 => char::from_u32(vk),
        0x60..=0x69 => char::from_u32(vk - vk::NUMPAD0 + 0x30),
        vk::DECIMAL | vk::OEM_PERIOD if field == Field::Addr => Some('.'),
        0x41..=0x5A if ch.is_none() => {
            let c = char::from_u32(vk)?;
            Some(if shift { c } else { c.to_ascii_lowercase() })
        }
        _ => None,
    };
    fallback.filter(|&c| field.takes(c)).map(fix)
}

/// The rows that can be picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Item {
    Edit(Field),
    MaxPlayers,
    StartHost,
    Stop,
    CopyInvite,
    Join,
    Hud,
    Entities,
    EntMax,
    StoryCoop,
    StreamCutscenes,
    StreamDialogueAudio,
    StreamQuality,
    StoryAutoRally,
    StoryEntMax,
    StoryAutoPartner,
    StoryRevive,
    StoryShareRewards,
    StoryNametags,
    StorySyncProps,
    SyncHostLoadout,
    ToggleForceCutscene,
    RallyToHost,
    BoardHostVehicle,
}

/// One line of a tab.
enum Line {
    Item { item: Item, label: String, value: String, tint: u32 },
    Button { item: Item, label: String, danger: bool },
    /// A box of large lines: what to tell the others.
    Card(Vec<(String, f32, u32)>),
    Text(String, u32),
}

impl Line {
    fn item(&self) -> Option<Item> {
        match self {
            Line::Item { item, .. } | Line::Button { item, .. } => Some(*item),
            _ => None,
        }
    }

    fn height(&self) -> f32 {
        match self {
            Line::Item { .. } => ROW,
            Line::Button { .. } => BUTTON,
            Line::Card(lines) => 0.020 + lines.iter().map(|(_, size, _)| size * 1.5).sum::<f32>(),
            Line::Text(..) => TEXT_ROW,
        }
    }
}

// The layout, in screen fractions.
const X: f32 = 0.040;
const Y: f32 = 0.090;
const W: f32 = 0.430;
const PAD: f32 = 0.016;
const HEAD: f32 = 0.058;
const TABBAR: f32 = 0.040;
const ROW: f32 = 0.034;
const BUTTON: f32 = 0.046;
const TEXT_ROW: f32 = 0.028;
const FOOT: f32 = 0.034;
const SIZE: f32 = 0.017;
/// Where a value being typed starts, from the panel's left edge.
const FIELD_AT: f32 = 0.42 * W;

/// How long a note stays.
const NOTE_MS: u64 = 4000;

pub struct Menu {
    open: bool,
    tab: Tab,
    /// The picked row, among the rows that can be picked.
    row: usize,
    editing: Option<Field>,
    buf: String,
    note: Option<(String, u32, u64)>,
    /// The clock of the last view.
    ms: u64,
    name: String,
    port: String,
    max_players: u32,
    host_code: String,
    addr: String,
    join_code: String,
}

impl Default for Menu {
    fn default() -> Self {
        Self::new()
    }
}

impl Menu {
    pub fn new() -> Menu {
        Menu {
            open: false,
            tab: Tab::Host,
            row: 0,
            editing: None,
            buf: String::new(),
            note: None,
            ms: 0,
            name: String::new(),
            port: config::DEFAULT_PORT.to_string(),
            max_players: 8,
            host_code: String::new(),
            addr: String::new(),
            join_code: String::new(),
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// Opens on the tab of the session in progress, with the settings' values.
    pub fn open(&mut self, view: &View) {
        let cfg = view.cfg;
        self.open = true;
        self.editing = None;
        self.row = 0;
        self.name = cfg.name.clone();
        self.port = cfg.port.to_string();
        self.max_players = cfg.max_players;
        self.host_code = cfg.host_code.clone();
        self.addr = cfg.join_addr.clone();
        self.join_code = cfg.join_code.clone();
        if view.hosting() {
            self.tab = Tab::Host;
        } else if view.joined() {
            self.tab = Tab::Join;
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.editing = None;
        self.buf.clear();
    }

    fn say(&mut self, text: &str, tint: u32) {
        self.note = Some((text.to_string(), tint, self.ms + NOTE_MS));
    }

    fn value(&self, field: Field) -> &str {
        match field {
            Field::Name => &self.name,
            Field::Port => &self.port,
            Field::HostCode => &self.host_code,
            Field::Addr => &self.addr,
            Field::JoinCode => &self.join_code,
        }
    }

    /// One key.  `menu_vk` is the key that opens and closes the menu.
    pub fn input(&mut self, input: Input, view: &View, menu_vk: u32) -> Vec<Action> {
        self.ms = view.ms;
        let mut out = Vec::new();
        if !self.open {
            if let Input::Key { vk, repeat: false, .. } = input
                && vk == menu_vk
            {
                self.open(view);
            }
            return out;
        }
        if let Some(field) = self.editing {
            self.typing(field, input, view, menu_vk, &mut out);
            return out;
        }
        let Input::Key { vk, shift, repeat, .. } = input else { return out };
        let lines = self.lines(view);
        let items: Vec<Item> = lines.iter().filter_map(Line::item).collect();
        self.row = self.row.min(items.len().saturating_sub(1));
        let current = items.get(self.row).copied();
        match vk {
            _ if vk == menu_vk && !repeat => self.close(),
            vk::ESC | vk::BACK if !repeat => self.close(),
            vk::UP if !items.is_empty() => self.row = (self.row + items.len() - 1) % items.len(),
            vk::DOWN if !items.is_empty() => self.row = (self.row + 1) % items.len(),
            vk::TAB if !repeat => self.step_tab(if shift { -1 } else { 1 }),
            vk::Q | vk::PRIOR if !repeat => self.step_tab(-1),
            vk::E | vk::NEXT if !repeat => self.step_tab(1),
            vk::LEFT | vk::RIGHT => {
                let step = if vk == vk::LEFT { -1 } else { 1 };
                match current {
                    Some(
                        item @ (Item::MaxPlayers
                        | Item::EntMax
                        | Item::Hud
                        | Item::Entities
                        | Item::StoryCoop
                        | Item::StreamCutscenes
                        | Item::StreamDialogueAudio
                        | Item::StreamQuality
                        | Item::StoryAutoRally
                        | Item::StoryEntMax),
                    ) => self.adjust(item, step, view, &mut out),
                    _ if !repeat => self.step_tab(step),
                    _ => {}
                }
            }
            vk::ENTER | vk::SPACE if !repeat => {
                if let Some(item) = current {
                    self.activate(item, view, &mut out);
                }
            }
            _ => {}
        }
        out
    }

    fn step_tab(&mut self, step: i32) {
        let at = TABS.iter().position(|t| *t == self.tab).unwrap_or(0) as i32;
        self.tab = TABS[(at + step).rem_euclid(TABS.len() as i32) as usize];
        self.row = 0;
    }

    fn adjust(&mut self, item: Item, step: i32, view: &View, out: &mut Vec<Action>) {
        match item {
            Item::MaxPlayers => {
                self.max_players = (self.max_players as i32 + step).clamp(2, 32) as u32;
            }
            Item::EntMax => {
                let n = (view.cfg.ent_max as i32 + step).clamp(1, 24) as usize;
                out.push(Action::EntMax(n));
            }
            Item::Hud => out.push(Action::Hud(!view.hud)),
            Item::Entities => out.push(Action::Entities(!view.cfg.entities)),
            Item::StoryCoop => out.push(Action::StoryCoop(!view.cfg.story_coop)),
            Item::StreamCutscenes => out.push(Action::StreamCutscenes(!view.cfg.stream_cutscenes)),
            Item::StreamDialogueAudio => {
                out.push(Action::StreamDialogueAudio(!view.cfg.stream_dialogue_audio))
            }
            Item::StreamQuality => out.push(Action::StreamQuality(view.cfg.stream_quality.step(step))),
            Item::StoryAutoRally => out.push(Action::StoryAutoRally(!view.cfg.story_auto_rally)),
            Item::StoryAutoPartner => out.push(Action::StoryAutoPartner(!view.cfg.story_auto_partner)),
            Item::StoryRevive => out.push(Action::StoryRevive(!view.cfg.story_revive)),
            Item::StoryShareRewards => out.push(Action::StoryShareRewards(!view.cfg.story_share_rewards)),
            Item::StoryNametags => out.push(Action::StoryNametags(!view.cfg.story_nametags)),
            Item::StorySyncProps => out.push(Action::StorySyncProps(!view.cfg.story_sync_props)),
            Item::StoryEntMax => {
                let n = (view.cfg.story_ent_max as i32 + step).clamp(4, 64) as usize;
                out.push(Action::StoryEntMax(n));
            }
            _ => {}
        }
    }

    fn activate(&mut self, item: Item, view: &View, out: &mut Vec<Action>) {
        match item {
            Item::Edit(field) => {
                self.editing = Some(field);
                self.buf = self.value(field).to_string();
            }
            Item::MaxPlayers => {
                self.max_players = if self.max_players >= 32 { 2 } else { self.max_players + 1 };
            }
            Item::EntMax => {
                let n = if view.cfg.ent_max >= 24 { 1 } else { view.cfg.ent_max + 1 };
                out.push(Action::EntMax(n));
            }
            Item::StoryEntMax => {
                let n = if view.cfg.story_ent_max >= 64 { 4 } else { view.cfg.story_ent_max + 4 };
                out.push(Action::StoryEntMax(n.min(64)));
            }
            Item::Hud
            | Item::Entities
            | Item::StoryCoop
            | Item::StreamCutscenes
            | Item::StreamDialogueAudio
            | Item::StreamQuality
            | Item::StoryAutoRally
            | Item::StoryAutoPartner
            | Item::StoryRevive
            | Item::StoryShareRewards
            | Item::StoryNametags
            | Item::StorySyncProps => self.adjust(item, 1, view, out),
            Item::SyncHostLoadout => {
                out.push(Action::SyncHostLoadout);
                self.say("syncing host weapon & ammo...", ink::DIM);
            }
            Item::ToggleForceCutscene => {
                out.push(Action::ToggleForceCutscene);
                self.say(
                    if view.force_cutscene {
                        "stopped manual cutscene stream"
                    } else {
                        "forcing cutscene stream ON"
                    },
                    ink::DIM,
                );
            }
            Item::RallyToHost => {
                out.push(Action::RallyToHost);
                self.say("rallying to host...", ink::DIM);
            }
            Item::BoardHostVehicle => {
                out.push(Action::BoardHostVehicle);
                self.say("boarding host vehicle...", ink::DIM);
            }
            Item::StartHost => {
                let Some(port) = self.port.parse::<u16>().ok().filter(|p| *p >= 1024) else {
                    self.say("the port is a number from 1024 to 65535", ink::BAD);
                    return;
                };
                out.push(Action::Host { port, max_players: self.max_players, code: self.host_code.clone() });
                self.row = 0;
                self.say("starting the server...", ink::DIM);
            }
            Item::Stop => {
                out.push(Action::Leave);
                self.row = 0;
                self.say(if view.hosting() { "stopped hosting" } else { "left the lobby" }, ink::DIM);
            }
            Item::CopyInvite => {
                let addr = &view.status.lan_addr;
                if addr.is_empty() {
                    self.say("the server is not up yet", ink::WARN);
                } else {
                    out.push(Action::Copy(format!("{addr}  code {}", view.cfg.host_code)));
                    self.say("copied: paste it to your friends", ink::OK);
                }
            }
            Item::Join => {
                let addr = config::clean_host(&self.addr);
                if addr.is_empty() {
                    self.say("type the host's address first", ink::BAD);
                    return;
                }
                let Some(code) = config::clean_code(&self.join_code) else {
                    self.say("the lobby code is 6 letters or digits", ink::BAD);
                    return;
                };
                out.push(Action::Join { addr, code });
                self.row = 0;
                self.say("joining...", ink::DIM);
            }
        }
    }

    fn typing(&mut self, field: Field, input: Input, view: &View, menu_vk: u32, out: &mut Vec<Action>) {
        let push = |menu: &mut Menu, c: char| {
            if menu.buf.chars().count() < field.cap() {
                menu.buf.push(c);
            }
        };
        match input {
            Input::Paste(text) => {
                for c in text.trim().chars() {
                    if let Some(c) = accept(field, Some(c), 0, false) {
                        push(self, c);
                    }
                }
            }
            Input::Key { vk, ch, ctrl, shift, repeat } => match vk {
                vk::ENTER if !repeat => self.commit(field, view, out),
                vk::ESC if !repeat => {
                    self.editing = None;
                    self.buf.clear();
                }
                _ if vk == menu_vk && !repeat => self.close(),
                vk::BACK => {
                    self.buf.pop();
                }
                _ if ctrl => {}
                _ => {
                    if let Some(c) = accept(field, ch, vk, shift) {
                        push(self, c);
                    }
                }
            },
        }
    }

    fn commit(&mut self, field: Field, view: &View, out: &mut Vec<Action>) {
        let text = self.buf.trim().to_string();
        match field {
            Field::Name => {
                if !text.is_empty() && !config::valid_name(&text) {
                    self.say("a name is 2-20 of A-Z a-z 0-9 _ . -", ink::BAD);
                    return;
                }
                if text != view.cfg.name {
                    out.push(Action::Name(text.clone()));
                }
                self.name = text;
            }
            Field::Port => {
                if text.parse::<u16>().ok().filter(|p| *p >= 1024).is_none() {
                    self.say("the port is a number from 1024 to 65535", ink::BAD);
                    return;
                }
                self.port = text;
            }
            Field::HostCode | Field::JoinCode => {
                let code = if text.is_empty() {
                    String::new()
                } else if let Some(code) = config::clean_code(&text) {
                    code
                } else {
                    self.say("a lobby code is 6 letters or digits", ink::BAD);
                    return;
                };
                if field == Field::HostCode {
                    self.host_code = code;
                } else {
                    self.join_code = code;
                }
            }
            Field::Addr => {
                if !text.is_empty() && config::clean_host(&text).is_empty() {
                    self.say("an address is an IP, like 192.168.1.20", ink::BAD);
                    return;
                }
                self.addr = text;
            }
        }
        self.editing = None;
        self.buf.clear();
    }

    // ---- What each tab shows --------------------------------------------

    fn name_line(&self) -> Line {
        let (value, tint) = if self.name.is_empty() {
            ("automatic".to_string(), ink::MUTED)
        } else {
            (self.name.clone(), ink::TEXT)
        };
        Line::Item { item: Item::Edit(Field::Name), label: "Your name".into(), value, tint }
    }

    fn lines(&self, view: &View) -> Vec<Line> {
        let status = view.status;
        let mut lines = Vec::new();
        match self.tab {
            Tab::Host if view.hosting() => {
                if !status.lan_error.is_empty() {
                    lines.push(Line::Card(vec![
                        ("THE SERVER DID NOT START".into(), 0.013, ink::MUTED),
                        (clip(&status.lan_error, 40), 0.016, ink::BAD),
                    ]));
                } else {
                    let addr = if status.lan_addr.is_empty() { "starting...".to_string() } else { status.lan_addr.clone() };
                    lines.push(Line::Card(vec![
                        ("YOUR FRIENDS JOIN".into(), 0.013, ink::MUTED),
                        (addr, 0.024, ink::TEXT),
                        (format!("CODE  {}", view.cfg.host_code), 0.022, ink::ACCENT),
                    ]));
                }
                lines.push(session_line(view));
                lines.push(Line::Button { item: Item::CopyInvite, label: "COPY ADDRESS AND CODE".into(), danger: false });
                lines.push(self.name_line());
                lines.push(Line::Button { item: Item::Stop, label: "STOP HOSTING".into(), danger: true });
            }
            Tab::Host => {
                lines.push(self.name_line());
                lines.push(Line::Item {
                    item: Item::Edit(Field::Port),
                    label: "Port".into(),
                    value: self.port.clone(),
                    tint: ink::TEXT,
                });
                lines.push(Line::Item {
                    item: Item::MaxPlayers,
                    label: "Max players".into(),
                    value: self.max_players.to_string(),
                    tint: ink::TEXT,
                });
                let (code, tint) = if self.host_code.is_empty() {
                    ("new one".to_string(), ink::MUTED)
                } else {
                    (self.host_code.clone(), ink::ACCENT)
                };
                lines.push(Line::Item { item: Item::Edit(Field::HostCode), label: "Lobby code".into(), value: code, tint });
                lines.push(Line::Button { item: Item::StartHost, label: "HOST A GAME".into(), danger: false });
                if view.joined() {
                    lines.push(Line::Text("Hosting leaves the lobby you are in.".into(), ink::WARN));
                }
            }
            Tab::Join if view.joined() => {
                lines.push(Line::Card(vec![
                    ("SERVER".into(), 0.013, ink::MUTED),
                    (view.cfg.join_addr.clone(), 0.024, ink::TEXT),
                    (format!("CODE  {}", view.cfg.join_code), 0.022, ink::ACCENT),
                ]));
                lines.push(session_line(view));
                lines.push(self.name_line());
                lines.push(Line::Button { item: Item::Stop, label: "LEAVE THE LOBBY".into(), danger: true });
            }
            Tab::Join => {
                lines.push(self.name_line());
                let (addr, tint) = if self.addr.is_empty() {
                    ("192.168.1.x".to_string(), ink::MUTED)
                } else {
                    (self.addr.clone(), ink::TEXT)
                };
                lines.push(Line::Item { item: Item::Edit(Field::Addr), label: "Host address".into(), value: addr, tint });
                let (code, tint) = if self.join_code.is_empty() {
                    ("------".to_string(), ink::MUTED)
                } else {
                    (self.join_code.clone(), ink::ACCENT)
                };
                lines.push(Line::Item { item: Item::Edit(Field::JoinCode), label: "Lobby code".into(), value: code, tint });
                lines.push(Line::Button { item: Item::Join, label: "JOIN".into(), danger: false });
                if view.hosting() {
                    lines.push(Line::Text("Joining stops your server.".into(), ink::WARN));
                }
            }
            Tab::Story => {
                if status.connected {
                    let mode_label = if status.story_in_cutscene {
                        ("IN CUTSCENE", ink::WARN)
                    } else if status.story_in_mission {
                        ("IN MISSION", ink::OK)
                    } else {
                        ("FREE ROAM", ink::DIM)
                    };
                    let mut card = vec![
                        ("STORY CO-OP STATUS".into(), 0.012, ink::MUTED),
                        (mode_label.0.into(), 0.020, mode_label.1),
                    ];
                    if !status.stream_status.is_empty() {
                        card.push((clip(&status.stream_status, 42), 0.013, ink::DIM));
                    }
                    if !status.story_objective.is_empty() {
                        card.push((clip(&status.story_objective, 42), 0.013, ink::ACCENT));
                    }
                    lines.push(Line::Card(card));
                }
                lines.push(Line::Item {
                    item: Item::StoryCoop,
                    label: "Story Co-op mode".into(),
                    value: on_off(view.cfg.story_coop).into(),
                    tint: if view.cfg.story_coop { ink::OK } else { ink::MUTED },
                });
                lines.push(Line::Item {
                    item: Item::StreamCutscenes,
                    label: "Cutscene video & audio".into(),
                    value: on_off(view.cfg.stream_cutscenes).into(),
                    tint: if view.cfg.stream_cutscenes { ink::OK } else { ink::MUTED },
                });
                lines.push(Line::Item {
                    item: Item::StreamDialogueAudio,
                    label: "Mission dialogue audio".into(),
                    value: on_off(view.cfg.stream_dialogue_audio).into(),
                    tint: if view.cfg.stream_dialogue_audio { ink::OK } else { ink::MUTED },
                });
                lines.push(Line::Item {
                    item: Item::StreamQuality,
                    label: "Stream quality".into(),
                    value: view.cfg.stream_quality.as_str().to_ascii_uppercase(),
                    tint: ink::ACCENT,
                });
                lines.push(Line::Item {
                    item: Item::StoryAutoPartner,
                    label: "Auto partner (Jason/Lucia)".into(),
                    value: on_off(view.cfg.story_auto_partner).into(),
                    tint: if view.cfg.story_auto_partner { ink::OK } else { ink::MUTED },
                });
                lines.push(Line::Item {
                    item: Item::StoryRevive,
                    label: "Downed & revive co-op".into(),
                    value: on_off(view.cfg.story_revive).into(),
                    tint: if view.cfg.story_revive { ink::OK } else { ink::MUTED },
                });
                lines.push(Line::Item {
                    item: Item::StoryShareRewards,
                    label: "Share cash & weapons".into(),
                    value: on_off(view.cfg.story_share_rewards).into(),
                    tint: if view.cfg.story_share_rewards { ink::OK } else { ink::MUTED },
                });
                lines.push(Line::Item {
                    item: Item::StoryAutoRally,
                    label: "Auto-rally after cutscenes".into(),
                    value: on_off(view.cfg.story_auto_rally).into(),
                    tint: if view.cfg.story_auto_rally { ink::OK } else { ink::MUTED },
                });
                lines.push(Line::Item {
                    item: Item::StoryEntMax,
                    label: "Mission entities shared".into(),
                    value: view.cfg.story_ent_max.to_string(),
                    tint: ink::TEXT,
                });
                if status.connected {
                    if status.role == "host" || view.hosting() {
                        let key = view.cfg.cutscene_key.to_ascii_uppercase();
                        let (label, danger) = if view.force_cutscene {
                            (format!("STOP CUTSCENE STREAM ({key})"), true)
                        } else {
                            (format!("FORCE CUTSCENE STREAM ({key})"), false)
                        };
                        lines.push(Line::Button { item: Item::ToggleForceCutscene, label, danger });
                    } else {
                        let key = view.cfg.rally_key.to_ascii_uppercase();
                        lines.push(Line::Button {
                            item: Item::RallyToHost,
                            label: format!("TELEPORT TO HOST ({key})"),
                            danger: false,
                        });
                        lines.push(Line::Button {
                            item: Item::BoardHostVehicle,
                            label: "BOARD HOST VEHICLE".into(),
                            danger: false,
                        });
                        lines.push(Line::Button {
                            item: Item::SyncHostLoadout,
                            label: "SYNC WEAPONS FROM HOST".into(),
                            danger: false,
                        });
                    }
                }
                lines.push(Line::Text(
                    format!(
                        "{} cutscene   {} rally   {} ping   port {}",
                        view.cfg.cutscene_key.to_ascii_uppercase(),
                        view.cfg.rally_key.to_ascii_uppercase(),
                        view.cfg.ping_key.to_ascii_uppercase(),
                        view.cfg.effective_stream_port()
                    ),
                    ink::MUTED,
                ));
            }
            Tab::Players => {
                if status.connected {
                    let me = if status.name.is_empty() { "you".to_string() } else { format!("{} (you)", status.name) };
                    let role = if status.role == "host" { "  host" } else { "" };
                    lines.push(Line::Text(format!("{me}{role}"), ink::ACCENT));
                    for peer in view.peers {
                        lines.push(Line::Text(peer.clone(), ink::TEXT));
                    }
                    if view.peers.is_empty() {
                        lines.push(Line::Text("Nobody else yet.".into(), ink::MUTED));
                    }
                } else {
                    lines.push(Line::Text("Not in a lobby.".into(), ink::MUTED));
                }
                if status.enabled {
                    let label = if view.hosting() { "STOP HOSTING" } else { "LEAVE THE LOBBY" };
                    lines.push(Line::Button { item: Item::Stop, label: label.into(), danger: true });
                }
            }
            Tab::Options => {
                lines.push(Line::Item {
                    item: Item::Hud,
                    label: "Status line".into(),
                    value: on_off(view.hud).into(),
                    tint: if view.hud { ink::OK } else { ink::MUTED },
                });
                lines.push(Line::Item {
                    item: Item::Entities,
                    label: "Share the host's street".into(),
                    value: on_off(view.cfg.entities).into(),
                    tint: if view.cfg.entities { ink::OK } else { ink::MUTED },
                });
                lines.push(Line::Item {
                    item: Item::StoryNametags,
                    label: "3D nametags & pings".into(),
                    value: on_off(view.cfg.story_nametags).into(),
                    tint: if view.cfg.story_nametags { ink::OK } else { ink::MUTED },
                });
                lines.push(Line::Item {
                    item: Item::StorySyncProps,
                    label: "Sync mission props".into(),
                    value: on_off(view.cfg.story_sync_props).into(),
                    tint: if view.cfg.story_sync_props { ink::OK } else { ink::MUTED },
                });
                lines.push(Line::Item {
                    item: Item::EntMax,
                    label: "Peds and cars shared".into(),
                    value: view.cfg.ent_max.to_string(),
                    tint: ink::TEXT,
                });
                lines.push(Line::Text("Fewer shared peds and cars: lighter for the others.".into(), ink::MUTED));
                lines.push(Line::Text(
                    format!(
                        "Menu {}  HUD {}  Ping {}  Players {}  Pad LB+Left",
                        view.cfg.menu_key.to_ascii_uppercase(),
                        view.cfg.hud_key.to_ascii_uppercase(),
                        view.cfg.ping_key.to_ascii_uppercase(),
                        view.cfg.players_key.to_ascii_uppercase()
                    ),
                    ink::MUTED,
                ));
            }
        }
        lines
    }

    // ---- Painting ----------------------------------------------------------

    /// The panel, as boxes and text.  Nothing when it is closed.
    pub fn draw(&self, view: &View) -> Vec<Draw> {
        const MAX_BODY: f32 = 0.62;
        let mut out = Vec::new();
        if !self.open {
            return out;
        }
        let lines = self.lines(view);
        let items: Vec<Item> = lines.iter().filter_map(Line::item).collect();
        let sel_idx = self.row.min(items.len().saturating_sub(1));
        let picked = items.get(sel_idx).copied();
        let sel_line_idx = picked.and_then(|p| lines.iter().position(|l| l.item() == Some(p))).unwrap_or(0);

        let full_body: f32 = lines.iter().map(Line::height).sum::<f32>() + 0.016;
        let (start, end, body_h) = if full_body <= MAX_BODY {
            (0, lines.len(), full_body)
        } else {
            let budget = MAX_BODY - 0.016;
            let mut s = 0usize;
            let mut e = 0usize;
            let mut sum = 0.0f32;
            for (i, line) in lines.iter().enumerate() {
                if sum + line.height() > budget && e > s {
                    break;
                }
                sum += line.height();
                e = i + 1;
            }
            while sel_line_idx >= e && e < lines.len() {
                sum += lines[e].height();
                e += 1;
                while sum > budget && s < sel_line_idx {
                    sum -= lines[s].height();
                    s += 1;
                }
            }
            while sel_line_idx < s && s > 0 {
                s -= 1;
                sum += lines[s].height();
                while sum > budget && e > sel_line_idx + 1 {
                    e -= 1;
                    sum -= lines[e].height();
                }
            }
            (s, e, (sum + 0.016).min(MAX_BODY))
        };

        let note = self.note.as_ref().filter(|(_, _, until)| view.ms < *until);
        let height = HEAD + TABBAR + body_h + if note.is_some() { TEXT_ROW } else { 0.0 } + FOOT;

        rect(&mut out, X, Y, W, height, ink::PANEL);
        rect(&mut out, X, Y, W, HEAD, ink::HEADER);
        rect(&mut out, X, Y, W, 0.003, ink::ACCENT);
        text(&mut out, "VICE LAN  STORY CO-OP", X + PAD, Y + (HEAD - 0.020) * 0.5, 0.020, ink::TEXT, 0);
        let (state, tint) = state_chip(view);
        text(&mut out, &state, X + W - PAD, Y + (HEAD - 0.014) * 0.5, 0.014, tint, 2);

        // The tabs.
        let top = Y + HEAD;
        let cell = W / TABS.len() as f32;
        for (i, tab) in TABS.iter().enumerate() {
            let x = X + cell * i as f32;
            let picked = *tab == self.tab;
            if picked {
                rect(&mut out, x, top, cell, TABBAR, ink::SEL);
                rect(&mut out, x, top + TABBAR - 0.003, cell, 0.003, ink::ACCENT);
            }
            let tint = if picked { ink::TEXT } else { ink::MUTED };
            text(&mut out, tab.label(), x + cell * 0.5, top + (TABBAR - 0.014) * 0.5, 0.014, tint, 1);
        }
        rect(&mut out, X, top + TABBAR, W, 0.0012, ink::LINE);

        // Visible lines inside scrollable viewport.
        let mut y = top + TABBAR + 0.008;
        if start > 0 {
            text(&mut out, "^", X + W - PAD * 0.6, top + TABBAR + 0.002, 0.011, ink::ACCENT, 2);
        }
        for line in &lines[start..end] {
            self.paint(&mut out, line, y, picked, view);
            y += line.height();
        }
        if end < lines.len() {
            text(&mut out, "v", X + W - PAD * 0.6, top + TABBAR + body_h - 0.015, 0.011, ink::ACCENT, 2);
        }
        y = top + TABBAR + body_h;
        if let Some((note, tint, _)) = note {
            text(&mut out, &clip(note, 52), X + PAD, y + (TEXT_ROW - 0.015) * 0.5, 0.015, *tint, 0);
            y += TEXT_ROW;
        }

        rect(&mut out, X, y, W, 0.0012, ink::LINE);
        let keys = if self.editing.is_some() {
            "type    CTRL+V paste    ENTER ok    ESC cancel"
        } else {
            "Q/E tabs   ARROWS move   ENTER select   ESC close"
        };
        text(&mut out, keys, X + PAD, y + (FOOT - 0.012) * 0.5, 0.012, ink::MUTED, 0);
        out
    }

    fn paint(&self, out: &mut Vec<Draw>, line: &Line, y: f32, picked: Option<Item>, view: &View) {
        match line {
            Line::Item { item, label, value, tint } => {
                let hot = picked == Some(*item);
                if hot {
                    rect(out, X + 0.006, y + 0.002, W - 0.012, ROW - 0.004, ink::SEL);
                    rect(out, X + 0.006, y + 0.002, 0.0028, ROW - 0.004, ink::ACCENT);
                }
                let ty = y + (ROW - SIZE) * 0.5;
                text(out, label, X + PAD, ty, SIZE, if hot { ink::TEXT } else { ink::DIM }, 0);
                if let Item::Edit(field) = item
                    && self.editing == Some(*field)
                {
                    rect(out, X + FIELD_AT, y + 0.004, W - FIELD_AT - PAD + 0.006, ROW - 0.008, ink::FIELD);
                    rect(out, X + FIELD_AT, y + ROW - 0.006, W - FIELD_AT - PAD + 0.006, 0.002, ink::ACCENT);
                    let caret = if (view.ms / 500).is_multiple_of(2) { "_" } else { "" };
                    let shown = tail(&self.buf, 26);
                    text(out, &format!("{shown}{caret}"), X + FIELD_AT + 0.008, ty, SIZE, ink::TEXT, 0);
                    return;
                }
                let adjustable = matches!(item, Item::MaxPlayers | Item::EntMax | Item::StreamQuality | Item::StoryEntMax);
                let value = if hot && adjustable { format!("<  {value}  >") } else { clip(value, 26) };
                text(out, &value, X + W - PAD, ty, SIZE, *tint, 2);
            }
            Line::Button { item, label, danger } => {
                let hot = picked == Some(*item);
                let fill = match (hot, danger) {
                    (true, true) => ink::DANGER_HOT,
                    (true, false) => ink::BUTTON_HOT,
                    (false, true) => ink::DANGER,
                    (false, false) => ink::BUTTON,
                };
                let h = BUTTON - 0.012;
                rect(out, X + PAD, y + 0.006, W - 2.0 * PAD, h, fill);
                let tint = if hot { ink::ON_HOT } else { ink::TEXT };
                text(out, label, X + W * 0.5, y + 0.006 + (h - 0.016) * 0.5, 0.016, tint, 1);
            }
            Line::Card(rows) => {
                let h = line.height() - 0.008;
                rect(out, X + PAD, y + 0.004, W - 2.0 * PAD, h, ink::FIELD);
                rect(out, X + PAD, y + 0.004, 0.003, h, ink::ACCENT);
                let mut ty = y + 0.014;
                for (row, size, tint) in rows {
                    text(out, row, X + PAD + 0.014, ty, *size, *tint, 0);
                    ty += size * 1.5;
                }
            }
            Line::Text(line, tint) => {
                text(out, &clip(line, 56), X + PAD, y + (TEXT_ROW - 0.015) * 0.5, 0.015, *tint, 0);
            }
        }
    }
}

/// What the session is doing, as one line.
fn session_line(view: &View) -> Line {
    let status = view.status;
    if status.connected {
        let players = view.peers.len() + 1;
        Line::Text(
            format!("In the lobby: {players}/{} players, ping {} ms", view.cfg.max_players, status.ping_ms),
            ink::OK,
        )
    } else if !status.error.is_empty() {
        Line::Text(clip(&status.error, 56), ink::BAD)
    } else {
        Line::Text("Connecting...".into(), ink::WARN)
    }
}

/// The header's right-hand side: the session in two words.
fn state_chip(view: &View) -> (String, u32) {
    let status = view.status;
    if !status.enabled {
        ("NOT IN A LOBBY".into(), ink::MUTED)
    } else if status.connected && status.role == "host" {
        (format!("HOSTING  {}", status.code), ink::ACCENT)
    } else if status.connected {
        (format!("IN LOBBY  {}", status.code), ink::OK)
    } else if !status.error.is_empty() {
        ("ERROR".into(), ink::BAD)
    } else {
        ("CONNECTING".into(), ink::WARN)
    }
}

fn on_off(on: bool) -> &'static str {
    if on { "ON" } else { "OFF" }
}

fn rect(out: &mut Vec<Draw>, x: f32, y: f32, w: f32, h: f32, rgba: u32) {
    out.push(Draw::Rect { x, y, w, h, rgba });
}

fn text(out: &mut Vec<Draw>, line: &str, x: f32, y: f32, size: f32, rgba: u32, align: i32) {
    if !line.is_empty() {
        out.push(Draw::Text { text: line.to_string(), x, y, size, rgba, align });
    }
}

/// `text`, cut to `chars` with `..` at the end.
pub fn clip(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_string();
    }
    let head: String = text.chars().take(chars.saturating_sub(2)).collect();
    format!("{head}..")
}

/// The end of `text`, the part being typed, when it is longer than `chars`.
fn tail(text: &str, chars: usize) -> String {
    let n = text.chars().count();
    if n <= chars {
        return text.to_string();
    }
    let rest: String = text.chars().skip(n - chars + 2).collect();
    format!("..{rest}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const F7: u32 = 0x76;

    fn key(vk: u32) -> Input {
        Input::Key { vk, ch: None, ctrl: false, shift: false, repeat: false }
    }

    /// A key that types `ch` on the layout, like a QWERTY one would.
    fn typed(ch: char) -> Input {
        let vk = match ch {
            'a'..='z' => ch.to_ascii_uppercase() as u32,
            'A'..='Z' | '0'..='9' => ch as u32,
            '.' => vk::OEM_PERIOD,
            _ => 0xBA,
        };
        Input::Key { vk, ch: Some(ch), ctrl: false, shift: false, repeat: false }
    }

    struct World {
        status: Status,
        cfg: Config,
        peers: Vec<String>,
    }

    impl World {
        fn new() -> World {
            World { status: Status::default(), cfg: Config::default(), peers: Vec::new() }
        }

        fn view(&self) -> View<'_> {
            View {
                status: &self.status,
                cfg: &self.cfg,
                peers: &self.peers,
                hud: true,
                force_cutscene: false,
                ms: 1000,
            }
        }
    }

    fn press(menu: &mut Menu, world: &World, keys: &[Input]) -> Vec<Action> {
        let mut out = Vec::new();
        for k in keys {
            out.extend(menu.input(k.clone(), &world.view(), F7));
        }
        out
    }

    fn type_text(menu: &mut Menu, world: &World, text: &str) {
        let keys: Vec<Input> = text.chars().map(typed).collect();
        press(menu, world, &keys);
    }

    #[test]
    fn the_menu_key_opens_it_and_escape_closes_it() {
        let world = World::new();
        let mut menu = Menu::new();
        press(&mut menu, &world, &[key(vk::DOWN)]);
        assert!(!menu.is_open(), "only the menu key opens it");
        press(&mut menu, &world, &[key(F7)]);
        assert!(menu.is_open());
        assert!(!menu.draw(&world.view()).is_empty());
        press(&mut menu, &world, &[key(vk::ESC)]);
        assert!(!menu.is_open());
        assert!(menu.draw(&world.view()).is_empty());
    }

    #[test]
    fn q_and_e_go_round_the_tabs() {
        let world = World::new();
        let mut menu = Menu::new();
        press(&mut menu, &world, &[key(F7)]);
        assert_eq!(menu.tab(), Tab::Host);
        press(&mut menu, &world, &[key(vk::E)]);
        assert_eq!(menu.tab(), Tab::Join);
        press(&mut menu, &world, &[key(vk::E)]);
        assert_eq!(menu.tab(), Tab::Story);
        press(&mut menu, &world, &[key(vk::Q), key(vk::Q), key(vk::Q)]);
        assert_eq!(menu.tab(), Tab::Options);
        // On a row with nothing to adjust, the arrows move between tabs too.
        press(&mut menu, &world, &[key(vk::E), key(vk::RIGHT)]);
        assert_eq!(menu.tab(), Tab::Join);
    }

    #[test]
    fn hosting_takes_the_port_and_the_room_size() {
        let world = World::new();
        let mut menu = Menu::new();
        // Port: second row.  Max players: third, one step down.
        press(&mut menu, &world, &[key(F7), key(vk::DOWN), key(vk::ENTER), key(vk::BACK), key(vk::BACK)]);
        type_text(&mut menu, &world, "80");
        press(&mut menu, &world, &[key(vk::ENTER), key(vk::DOWN), key(vk::LEFT)]);
        let actions = press(&mut menu, &world, &[key(vk::DOWN), key(vk::DOWN), key(vk::ENTER)]);
        assert_eq!(actions, vec![Action::Host { port: 7780, max_players: 7, code: String::new() }]);
    }

    #[test]
    fn joining_takes_an_address_and_a_code_typed_on_an_azerty_keyboard() {
        let world = World::new();
        let mut menu = Menu::new();
        press(&mut menu, &world, &[key(F7), key(vk::E), key(vk::DOWN), key(vk::ENTER)]);
        // "192.168.1.20" without Shift on AZERTY: & ç ( ; ...  The keys' own
        // digits stand in, and the ;. key gives the dot.
        let azerty = [
            ('&', 0x31), ('ç', 0x39), ('é', 0x32), (';', vk::OEM_PERIOD), ('&', 0x31), ('§', 0x36), ('_', 0x38),
            (';', vk::OEM_PERIOD), ('&', 0x31), (';', vk::OEM_PERIOD), ('é', 0x32), ('à', 0x30),
        ];
        for (ch, code) in azerty {
            press(&mut menu, &world, &[Input::Key { vk: code, ch: Some(ch), ctrl: false, shift: false, repeat: false }]);
        }
        press(&mut menu, &world, &[key(vk::ENTER), key(vk::DOWN), key(vk::ENTER)]);
        type_text(&mut menu, &world, "k7x-q2m");
        press(&mut menu, &world, &[key(vk::ENTER), key(vk::DOWN)]);
        let actions = press(&mut menu, &world, &[key(vk::ENTER)]);
        assert_eq!(actions, vec![Action::Join { addr: "192.168.1.20:7777".into(), code: "K7XQ2M".into() }]);
    }

    #[test]
    fn a_pasted_address_is_kept_to_what_an_address_takes() {
        let world = World::new();
        let mut menu = Menu::new();
        press(&mut menu, &world, &[key(F7), key(vk::E), key(vk::DOWN), key(vk::ENTER)]);
        press(&mut menu, &world, &[Input::Paste("  192.168.1.20:9000 \r\n".into()), key(vk::ENTER)]);
        assert_eq!(menu.addr, "192.168.1.20:9000");
    }

    #[test]
    fn a_join_without_a_code_says_why_and_does_nothing() {
        let mut world = World::new();
        world.cfg.join_addr = "192.168.1.20:7777".into();
        let mut menu = Menu::new();
        let actions = press(&mut menu, &world, &[key(F7), key(vk::E), key(vk::UP), key(vk::ENTER)]);
        assert!(actions.is_empty());
        let note = menu.note.clone().unwrap();
        assert!(note.0.contains("code"));
        assert_eq!(note.1, ink::BAD);
    }

    #[test]
    fn a_bad_name_is_refused_and_a_good_one_is_sent() {
        let world = World::new();
        let mut menu = Menu::new();
        press(&mut menu, &world, &[key(F7), key(vk::ENTER)]);
        type_text(&mut menu, &world, "x");
        assert!(press(&mut menu, &world, &[key(vk::ENTER)]).is_empty());
        assert!(menu.editing.is_some(), "still typing after a refusal");
        type_text(&mut menu, &world, "ena");
        assert_eq!(press(&mut menu, &world, &[key(vk::ENTER)]), vec![Action::Name("xena".into())]);
    }

    #[test]
    fn while_hosting_the_tab_shows_the_invite_and_stop() {
        let mut world = World::new();
        world.cfg.enabled = true;
        world.cfg.host_code = "K7XQ2M".into();
        world.status.enabled = true;
        world.status.lan_addr = "192.168.1.166:7777".into();
        let mut menu = Menu::new();
        press(&mut menu, &world, &[key(F7)]);
        let copied = press(&mut menu, &world, &[key(vk::ENTER)]);
        assert_eq!(copied, vec![Action::Copy("192.168.1.166:7777  code K7XQ2M".into())]);
        let drawn = menu.draw(&world.view());
        assert!(drawn.iter().any(|d| matches!(d, Draw::Text { text, .. } if text == "192.168.1.166:7777")));
        let stop = press(&mut menu, &world, &[key(vk::UP), key(vk::ENTER)]);
        assert_eq!(stop, vec![Action::Leave]);
    }

    #[test]
    fn story_tab_controls_work_for_host_and_client() {
        let mut host = World::new();
        host.status.enabled = true;
        host.status.connected = true;
        host.status.role = "host".into();
        host.status.story_in_mission = true;
        host.status.story_objective = "Follow the van".into();

        let mut menu = Menu::new();
        press(&mut menu, &host, &[key(F7), key(vk::E), key(vk::E)]);
        assert_eq!(menu.tab(), Tab::Story);
        assert_eq!(press(&mut menu, &host, &[key(vk::ENTER)]), vec![Action::StoryCoop(false)]);
        // Stream quality row (4th row -> index 3).
        assert_eq!(
            press(&mut menu, &host, &[key(vk::DOWN), key(vk::DOWN), key(vk::DOWN), key(vk::RIGHT)]),
            vec![Action::StreamQuality(config::StreamQuality::High)]
        );
        // Auto-partner row (5th row -> index 4).
        assert_eq!(
            press(&mut menu, &host, &[key(vk::DOWN), key(vk::ENTER)]),
            vec![Action::StoryAutoPartner(false)]
        );
        // Revive row (6th row -> index 5).
        assert_eq!(
            press(&mut menu, &host, &[key(vk::DOWN), key(vk::ENTER)]),
            vec![Action::StoryRevive(false)]
        );
        // Rewards row (7th row -> index 6).
        assert_eq!(
            press(&mut menu, &host, &[key(vk::DOWN), key(vk::ENTER)]),
            vec![Action::StoryShareRewards(false)]
        );
        // Host button at bottom (index 9: 3 downs from index 6).
        assert_eq!(
            press(&mut menu, &host, &[key(vk::DOWN), key(vk::DOWN), key(vk::DOWN), key(vk::ENTER)]),
            vec![Action::ToggleForceCutscene]
        );

        let mut cli = World::new();
        cli.cfg.mode = Mode::Join;
        cli.status.enabled = true;
        cli.status.connected = true;
        cli.status.role = "client".into();
        let mut cli_menu = Menu::new();
        press(&mut cli_menu, &cli, &[key(F7), key(vk::E)]);
        assert_eq!(cli_menu.tab(), Tab::Story);
        // UP wraps to last client button (SyncHostLoadout -> BoardHostVehicle -> RallyToHost).
        assert_eq!(press(&mut cli_menu, &cli, &[key(vk::UP), key(vk::ENTER)]), vec![Action::SyncHostLoadout]);
        assert_eq!(press(&mut cli_menu, &cli, &[key(vk::UP), key(vk::ENTER)]), vec![Action::BoardHostVehicle]);
        assert_eq!(press(&mut cli_menu, &cli, &[key(vk::UP), key(vk::ENTER)]), vec![Action::RallyToHost]);
    }

    #[test]
    fn everything_drawn_stays_on_screen() {
        let mut world = World::new();
        world.status.enabled = true;
        world.status.connected = true;
        world.peers = (0..8).map(|i| format!("player{i}")).collect();
        let mut menu = Menu::new();
        press(&mut menu, &world, &[key(F7)]);
        for _ in 0..5 {
            for d in menu.draw(&world.view()) {
                if let Draw::Rect { x, y, w, h, .. } = d {
                    assert!(x >= 0.0 && y >= 0.0 && x + w <= 1.0 && y + h <= 1.0, "{d:?}");
                }
            }
            press(&mut menu, &world, &[key(vk::E)]);
        }

        for role in ["host", "client"] {
            let mut w = World::new();
            w.status.enabled = true;
            w.status.connected = true;
            w.status.role = role.into();
            w.status.story_in_mission = true;
            w.status.story_objective = "Test objective".into();
            w.status.stream_status = "Streaming 30 fps".into();
            let mut m = Menu::new();
            press(&mut m, &w, &[key(F7), key(vk::E), key(vk::E)]);
            // Also scroll to bottom item to verify viewport scrolling stays on screen.
            press(&mut m, &w, &[key(vk::UP)]);
            for d in m.draw(&w.view()) {
                if let Draw::Rect { x, y, w: rw, h, .. } = d {
                    assert!(x >= 0.0 && y >= 0.0 && x + rw <= 1.0 && y + h <= 1.0, "{role}: {d:?}");
                }
            }
        }
    }
}
