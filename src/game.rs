//! The game half: ViceHook's exports, the script fiber, the local ped and the
//! puppets of the other players.
//!
//! Nothing here allocates a hook of its own: ViceHook already runs script
//! fibers, spawns peds and draws an overlay, so the mod calls its exports and
//! stays a guest. Everything the fiber reads goes to [`crate::share`]; the net
//! thread never calls a native.

use std::collections::HashMap;
use std::ffi::{CString, c_void};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::audio;
use crate::capture;
use crate::codec;
use crate::config::Config;
use crate::entities;
use crate::glide::{Glide, shortest_angle};
use crate::legs::{self, Pace, Pacer};
use crate::live::Live;
use crate::menu::{Action, Draw, Menu, View};
use crate::model;
use crate::net;
use crate::proto::{Gun, PF_AIMING, PF_COVER, PF_CROUCH, PF_DOWNED, PF_RELOAD, Ride, Shot, World};
use crate::share::{Command, Local, Peer, Shared, Status};
use crate::story::{
    self, Boom, CashTracker, CutsceneDetector, DownedState, DownedTick, Hit, HostRide, PING_ENEMY,
    PING_POINT, PING_VEHICLE, Ping, RallyTarget, RallyTracker, Revive, StoryState, StreamMode,
};
use crate::stream;

// ---- Win32 -----------------------------------------------------------------

type Module = *mut c_void;

/// `MEMORY_BASIC_INFORMATION`, for the reads the create path makes into the
/// game's own structures. Only `state` and `protect` are read here; the rest is
/// what `VirtualQuery` fills.
#[repr(C)]
#[allow(dead_code)]
struct MemoryBasicInformation {
    base: *mut c_void,
    allocation_base: *mut c_void,
    allocation_protect: u32,
    partition_id: u16,
    region_size: usize,
    state: u32,
    protect: u32,
    kind: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> Module;
    fn GetProcAddress(module: Module, name: *const u8) -> *mut c_void;
    fn GetModuleFileNameW(module: Module, out: *mut u16, size: u32) -> u32;
    fn VirtualQuery(address: *const c_void, out: *mut MemoryBasicInformation, size: usize) -> usize;
    fn GetLocalTime(out: *mut LocalTime);
}

/// `SYSTEMTIME`, for the clock the legs test's own log is stamped with.
#[repr(C)]
#[derive(Default)]
#[allow(dead_code)]
struct LocalTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    millis: u16,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetAsyncKeyState(key: i32) -> i16;
}

// ---- ViceHook's exports ----------------------------------------------------

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct VhFlow {
    running: i32,
    ticking: i32,
    busy: i32,
    active_nodes: i32,
}

type ScriptMain = unsafe extern "system" fn();
type FnScriptRegister = unsafe extern "system" fn(Module, ScriptMain);
type FnScriptUnregister = unsafe extern "system" fn(Module);
type FnScriptWait = unsafe extern "system" fn(u32);
type FnNativeInit = unsafe extern "system" fn(u64);
type FnNativePush = unsafe extern "system" fn(u64);
type FnNativeCall = unsafe extern "system" fn() -> *mut u64;
type FnNativeExists = unsafe extern "system" fn(u64) -> i32;
type FnDrawText = unsafe extern "system" fn(*const u8, f32, f32, f32, u32, i32);
type FnDrawRect = unsafe extern "system" fn(f32, f32, f32, f32, u32);
type FnNotify = unsafe extern "system" fn(*const u8);
type FnLog = unsafe extern "system" fn(*const u8);
type FnSpawnPed = unsafe extern "system" fn(u64, Vec3, f32, *mut Entity) -> i32;
type FnKeyboard = unsafe extern "system" fn(u32, u16, u8, i32, i32, i32, i32);
type FnKeyboardRegister = unsafe extern "system" fn(FnKeyboard);
type FnBlockGameInput = unsafe extern "system" fn(u32);
type FnGetFlowState = unsafe extern "system" fn(*mut VhFlow) -> i32;
type FnSetFlowRunning = unsafe extern "system" fn(i32) -> i32;
type FnHudObjective = unsafe extern "system" fn(*const u8, i32) -> i32;
type FnHudObjectiveClear = unsafe extern "system" fn() -> i32;
type FnHudObjectiveGet = unsafe extern "system" fn(*mut u8, i32) -> i32;
type FnHudSubtitleCount = unsafe extern "system" fn() -> i32;
type FnHudNotice = unsafe extern "system" fn(i32, *const u8, f32) -> i32;
type FnHoldGameSaves = unsafe extern "system" fn(u32) -> u32;
type FnDropHeldSaves = unsafe extern "system" fn(u32);
type FnMapMarkerAddForEntity = unsafe extern "system" fn(Entity, u32) -> i32;
type FnMapMarkerRemove = unsafe extern "system" fn(i32) -> i32;
type FnMapMarkerColour = unsafe extern "system" fn(i32, u32) -> i32;
type FnWorldGetAll = unsafe extern "system" fn(i32, *mut Entity, i32) -> i32;
type FnCreateTextureFromPixels = unsafe extern "system" fn(*const u32, i32, i32) -> i32;
type FnSetTexturePixels = unsafe extern "system" fn(i32, *const u32, i32, i32) -> i32;
type FnDrawImage = unsafe extern "system" fn(i32, f32, f32, f32, f32, f32);

const VH_NOTICE_TOAST: i32 = 11;

const VH_MARKER_FRIENDLY: u32 = 0xFAAB_68A9;
const VH_MARKER_OBJECTIVE: u32 = 0x1857_A152;
const VH_MARKER_WAYPOINT: u32 = 0x85C4_987B;
const VH_MARKER_COLOUR_RED: u32 = 0x4A03_AC42;
const VH_MARKER_COLOUR_GREEN: u32 = 0x0493_C56C;
const VH_MARKER_COLOUR_LIGHT_BLUE: u32 = 0xBAA4_FFB4;
const VH_MARKER_COLOUR_YELLOW: u32 = 0x020E_AFA0;

const VH_WORLD_PEDS: i32 = 0;
const VH_WORLD_VEHICLES: i32 = 1;
const VH_WORLD_OBJECTS: i32 = 2;

const VH_MONEY_WALLET: i32 = 0;
#[allow(dead_code)]
const VH_PAD_PLAYSTATION: i32 = 2;

const PAD_UP: u16 = 0x0001;
const PAD_DOWN: u16 = 0x0002;
const PAD_LEFT: u16 = 0x0004;
const PAD_RIGHT: u16 = 0x0008;
const PAD_LB: u16 = 0x0100;
const PAD_RB: u16 = 0x0200;
const PAD_A: u16 = 0x1000;
const PAD_B: u16 = 0x2000;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct VhPad {
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    thumb_lx: i16,
    thumb_ly: i16,
    thumb_rx: i16,
    thumb_ry: i16,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct VhWornKey {
    item: u32,
    category: u32,
    key: [u8; 12],
    has_key: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct VhAmmo {
    weapon: u32,
    magazine_size: i32,
    rounds: i32,
    total: i32,
}

type FnGetPadState = unsafe extern "system" fn(*mut VhPad) -> i32;
type FnGetPadKind = unsafe extern "system" fn() -> i32;
type FnMapMarkerAdd = unsafe extern "system" fn(Vec3, u32) -> i32;
type FnMapMarkerMove = unsafe extern "system" fn(i32, Vec3) -> i32;
type FnMapMarkerScale = unsafe extern "system" fn(i32, f32) -> i32;
type FnHudPrompt = unsafe extern "system" fn(*const u8) -> i32;
type FnHudPromptPressed = unsafe extern "system" fn(i32) -> i32;
type FnHudPromptDelete = unsafe extern "system" fn(i32);
type FnPedWornKeys = unsafe extern "system" fn(Entity, *mut VhWornKey, i32) -> i32;
type FnPedWornEquip = unsafe extern "system" fn(Entity, *const u8) -> i32;
type FnMoneyGet = unsafe extern "system" fn(i32) -> i64;
type FnMoneyAdd = unsafe extern "system" fn(i32, i64) -> i32;
type FnGiveWeapon = unsafe extern "system" fn(Entity, u32) -> i32;
type FnPedAmmo = unsafe extern "system" fn(Entity, *mut VhAmmo, i32) -> i32;
type FnPedAmmoSet = unsafe extern "system" fn(Entity, u32, i32, i32) -> i32;
type FnGetVehicleParts = unsafe extern "system" fn(Entity, *mut u32, i32) -> i32;
type FnAddVehiclePart = unsafe extern "system" fn(Entity, u32) -> i32;
type FnVehiclePlateGet = unsafe extern "system" fn(Entity, *mut u8, i32) -> i32;
type FnVehiclePlateSet = unsafe extern "system" fn(Entity, *const u8) -> i32;
type FnRadioStationNow = unsafe extern "system" fn() -> u32;
type FnRadioStationTune = unsafe extern "system" fn(u32) -> i32;
type FnSpawnObject = unsafe extern "system" fn(u64, Vec3, *mut Entity) -> i32;

struct Hook {
    script_register: FnScriptRegister,
    script_unregister: Option<FnScriptUnregister>,
    script_wait: FnScriptWait,
    native_init: FnNativeInit,
    native_push: FnNativePush,
    native_call: FnNativeCall,
    native_exists: Option<FnNativeExists>,
    spawn_ped: FnSpawnPed,
    draw_text: FnDrawText,
    draw_rect: Option<FnDrawRect>,
    notify: Option<FnNotify>,
    log: Option<FnLog>,
    keyboard_register: Option<FnKeyboardRegister>,
    block_game_input: Option<FnBlockGameInput>,
    get_flow_state: Option<FnGetFlowState>,
    set_flow_running: Option<FnSetFlowRunning>,
    hud_objective: Option<FnHudObjective>,
    hud_objective_clear: Option<FnHudObjectiveClear>,
    hud_objective_get: Option<FnHudObjectiveGet>,
    hud_subtitle_count: Option<FnHudSubtitleCount>,
    hud_notice: Option<FnHudNotice>,
    hold_game_saves: Option<FnHoldGameSaves>,
    drop_held_saves: Option<FnDropHeldSaves>,
    map_marker_add_for_entity: Option<FnMapMarkerAddForEntity>,
    map_marker_remove: Option<FnMapMarkerRemove>,
    map_marker_colour: Option<FnMapMarkerColour>,
    world_get_all: Option<FnWorldGetAll>,
    create_texture_from_pixels: Option<FnCreateTextureFromPixels>,
    set_texture_pixels: Option<FnSetTexturePixels>,
    draw_image: Option<FnDrawImage>,
    get_pad_state: Option<FnGetPadState>,
    #[allow(dead_code)]
    get_pad_kind: Option<FnGetPadKind>,
    map_marker_add: Option<FnMapMarkerAdd>,
    map_marker_move: Option<FnMapMarkerMove>,
    map_marker_scale: Option<FnMapMarkerScale>,
    hud_prompt: Option<FnHudPrompt>,
    hud_prompt_pressed: Option<FnHudPromptPressed>,
    hud_prompt_delete: Option<FnHudPromptDelete>,
    ped_worn_keys: Option<FnPedWornKeys>,
    ped_worn_equip: Option<FnPedWornEquip>,
    money_get: Option<FnMoneyGet>,
    money_add: Option<FnMoneyAdd>,
    give_weapon: Option<FnGiveWeapon>,
    ped_ammo: Option<FnPedAmmo>,
    ped_ammo_set: Option<FnPedAmmoSet>,
    get_vehicle_parts: Option<FnGetVehicleParts>,
    add_vehicle_part: Option<FnAddVehiclePart>,
    vehicle_plate_get: Option<FnVehiclePlateGet>,
    vehicle_plate_set: Option<FnVehiclePlateSet>,
    radio_station_now: Option<FnRadioStationNow>,
    radio_station_tune: Option<FnRadioStationTune>,
    spawn_object: Option<FnSpawnObject>,
}

impl Hook {
    /// Finds ViceHook in this process and takes the exports we need. `None`
    /// when the DLL is not loaded or is older than the SDK.
    unsafe fn resolve() -> Option<Hook> {
        let name: Vec<u16> = "ViceHook.dll".encode_utf16().chain(Some(0)).collect();
        let module = unsafe { GetModuleHandleW(name.as_ptr()) };
        if module.is_null() {
            return None;
        }
        unsafe fn symbol<T>(module: Module, name: &str) -> Option<T> {
            let name = CString::new(name).ok()?;
            let found = unsafe { GetProcAddress(module, name.as_ptr() as *const u8) };
            if found.is_null() {
                None
            } else {
                Some(unsafe { std::mem::transmute_copy(&found) })
            }
        }
        Some(Hook {
            script_register: unsafe { symbol(module, "scriptRegister") }?,
            script_unregister: unsafe { symbol(module, "scriptUnregister") },
            script_wait: unsafe { symbol(module, "scriptWait") }?,
            native_init: unsafe { symbol(module, "nativeInit") }?,
            native_push: unsafe { symbol(module, "nativePush64") }?,
            native_call: unsafe { symbol(module, "nativeCall") }?,
            native_exists: unsafe { symbol(module, "nativeExists") },
            spawn_ped: unsafe { symbol(module, "spawnPed") }?,
            draw_text: unsafe { symbol(module, "drawText") }?,
            draw_rect: unsafe { symbol(module, "drawRect") },
            notify: unsafe { symbol(module, "showNotification") },
            log: unsafe { symbol(module, "logLine") },
            keyboard_register: unsafe { symbol(module, "keyboardHandlerRegister") },
            block_game_input: unsafe { symbol(module, "blockGameInput") },
            get_flow_state: unsafe { symbol(module, "getFlowState") },
            set_flow_running: unsafe { symbol(module, "setFlowRunning") },
            hud_objective: unsafe { symbol(module, "hudObjective") },
            hud_objective_clear: unsafe { symbol(module, "hudObjectiveClear") },
            hud_objective_get: unsafe { symbol(module, "hudObjectiveGet") },
            hud_subtitle_count: unsafe { symbol(module, "hudSubtitleCount") },
            hud_notice: unsafe { symbol(module, "hudNotice") },
            hold_game_saves: unsafe { symbol(module, "holdGameSaves") },
            drop_held_saves: unsafe { symbol(module, "dropHeldSaves") },
            map_marker_add_for_entity: unsafe { symbol(module, "mapMarkerAddForEntity") },
            map_marker_remove: unsafe { symbol(module, "mapMarkerRemove") },
            map_marker_colour: unsafe { symbol(module, "mapMarkerColour") },
            world_get_all: unsafe { symbol(module, "worldGetAll") },
            create_texture_from_pixels: unsafe { symbol(module, "createTextureFromPixels") },
            set_texture_pixels: unsafe { symbol(module, "setTexturePixels") },
            draw_image: unsafe { symbol(module, "drawImage") },
            get_pad_state: unsafe { symbol(module, "getPadState") },
            get_pad_kind: unsafe { symbol(module, "getPadKind") },
            map_marker_add: unsafe { symbol(module, "mapMarkerAdd") },
            map_marker_move: unsafe { symbol(module, "mapMarkerMove") },
            map_marker_scale: unsafe { symbol(module, "mapMarkerScale") },
            hud_prompt: unsafe { symbol(module, "hudPrompt") },
            hud_prompt_pressed: unsafe { symbol(module, "hudPromptPressed") },
            hud_prompt_delete: unsafe { symbol(module, "hudPromptDelete") },
            ped_worn_keys: unsafe { symbol(module, "pedWornKeys") },
            ped_worn_equip: unsafe { symbol(module, "pedWornEquip") },
            money_get: unsafe { symbol(module, "moneyGet") },
            money_add: unsafe { symbol(module, "moneyAdd") },
            give_weapon: unsafe { symbol(module, "giveWeapon") },
            ped_ammo: unsafe { symbol(module, "pedAmmo") },
            ped_ammo_set: unsafe { symbol(module, "pedAmmoSet") },
            get_vehicle_parts: unsafe { symbol(module, "getVehicleParts") },
            add_vehicle_part: unsafe { symbol(module, "addVehiclePart") },
            vehicle_plate_get: unsafe { symbol(module, "vehiclePlateGet") },
            vehicle_plate_set: unsafe { symbol(module, "vehiclePlateSet") },
            radio_station_now: unsafe { symbol(module, "radioStationNow") },
            radio_station_tune: unsafe { symbol(module, "radioStationTune") },
            spawn_object: unsafe { symbol(module, "spawnObject") },
        })
    }
}

// ---- Value types and natives ----------------------------------------------

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Vec3 {
    x: f32,
    y: f32,
    z: f32,
    w: f32,
}

impl Vec3 {
    fn at(p: [f32; 3]) -> Vec3 {
        Vec3 { x: p[0], y: p[1], z: p[2], w: 0.0 }
    }
}

/// A script entity reference: two cells, all zero when there is none.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Entity {
    a: u64,
    b: u64,
}

impl Entity {
    fn valid(&self) -> bool {
        self.a != 0 || self.b != 0
    }

    fn cells(&self) -> [u64; 2] {
        [self.a, self.b]
    }
}

mod id {
    pub const PLAYER_PED_ID: u64 = 0x6471_F11F_F69D_8A77;
    pub const GET_ENTITY_COORDS: u64 = 0x6C66_0BB2_5792_A0F9;
    pub const GET_ENTITY_HEADING: u64 = 0x91D0_AAF8_3DCF_226A;
    pub const GET_ENTITY_HEALTH: u64 = 0x158C_3F08_7DC9_7878;
    pub const IS_PED_DEAD_OR_DYING: u64 = 0x7736_AFC7_CCE8_2124;
    /// Places the entity's own origin, not its centre: `SET_ENTITY_COORDS`
    /// lifts a ped by its size, which is what made the puppets hover.
    pub const SET_ENTITY_COORDS_NO_OFFSET: u64 = 0x53E2_5C7A_DC65_CCAE;
    pub const SET_ENTITY_VELOCITY: u64 = 0x9169_2E90_E366_4484;
    /// How fast the engine itself has the entity moving: the number its gait is
    /// blended from.
    pub const SET_ENTITY_HEADING: u64 = 0xBA3B_9AE4_30D4_63F9;
    pub const DOES_ENTITY_EXIST: u64 = 0xD1F0_E988_2BD4_2914;
    pub const SET_ENTITY_VISIBLE: u64 = 0x37B2_7ED0_E86B_4B03;
    pub const SET_ENTITY_INVINCIBLE: u64 = 0x3BD9_0347_5A3C_78C9;
    pub const DELETE_ENTITY: u64 = 0x42E6_5B68_B32C_7387;
    pub const DELETE_PED: u64 = 0x066C_9A3A_33F1_0EBF;
    pub const DELETE_VEHICLE: u64 = 0x73B5_8F07_1DF5_6F62;
    pub const IS_ENTITY_A_PED: u64 = 0xD225_B15A_307E_896E;
    pub const IS_ENTITY_A_VEHICLE: u64 = 0xA033_13B3_3C26_950B;
    pub const IS_PED_A_PLAYER: u64 = 0x7393_4974_EDAC_B3CB;
    pub const GET_ENTITY_MODEL: u64 = 0x6DEF_2C9A_2589_560C;
    /// The game's own list of what is around a ped: they write a pointer to
    /// their managed array into the buffer, not the list itself.
    pub const GET_PED_NEARBY_PEDS: u64 = 0x8173_B594_DC07_0A03;
    pub const GET_PED_NEARBY_VEHICLES: u64 = 0x05DE_F27D_3007_9634;
    /// The nearest ped or vehicle around a point: the fallback when the game's
    /// own list cannot be read.
    pub const GET_CLOSEST_PED: u64 = 0x5880_7E9B_3CC5_4789;
    pub const GET_CLOSEST_VEHICLE: u64 = 0xC9BA_E7E4_AD0B_A2FC;
    // Per-frame density multipliers: stop calling them and the city comes back.
    pub const SET_PED_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0x20E1_0293_D13A_DD21;
    pub const SET_SCENARIO_PED_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0x5E3F_C767_85AA_9EBC;
    pub const SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0x03D8_4ECC_9F9C_8B14;
    pub const SET_RANDOM_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0x6F1E_15F3_E06E_2BBB;
    pub const SET_ENTITY_AS_MISSION_ENTITY: u64 = 0xF7D1_A791_23E6_3D77;
    // Making a puppet *do* something: the engine only animates what it moves
    // itself, so a replicated ped is tasked to walk and a car is driven.
    pub const TASK_GO_STRAIGHT_TO_COORD: u64 = 0xB0E1_9074_2894_A84B;
    // A double's gait: the walk task again, this time left alive between two
    // placements, and what the engine says the ped is doing with it.
    pub const CLEAR_PED_TASKS: u64 = 0xE950_0D32_1E10_C3ED;
    pub const SET_PED_KEEP_TASK: u64 = 0xF043_FD10_68E2_C789;
    pub const GET_ENTITY_SPEED: u64 = 0x5ACC_207E_0494_5AEF;
    pub const IS_PED_WALKING: u64 = 0xD464_F8E5_21B3_E7B4;
    pub const IS_PED_RUNNING: u64 = 0xE890_D75D_3AD7_9003;
    pub const IS_PED_SPRINTING: u64 = 0xD3F0_3E97_A81B_A832;
    pub const GET_PED_DESIRED_MOVE_BLEND_RATIO: u64 = 0x357A_EC12_7AE8_2B59;
    pub const GET_SCRIPT_TASK_STATUS: u64 = 0x79CD_772A_880E_4147;
    /// `joaat("SCRIPT_TASK_GO_STRAIGHT_TO_COORD")`: the earlier engines name a
    /// script task with the `SCRIPT_` prefix when its status is asked for, and
    /// answer `7` for a name the ped has no task under.  The status asked with
    /// `joaat("TASK_GO_STRAIGHT_TO_COORD")` was therefore `7` whatever the ped
    /// was doing.
    pub const SCRIPT_TASK_WALK_NAME: u64 = 0x7D8F_4411;
    /// `joaat("TASK_GO_STRAIGHT_TO_COORD")`, the name the first measurement
    /// asked by: logged beside the other, so the log settles which one counts.
    pub const TASK_WALK_NAME: u64 = 0x80A9_E7A7;
    /// Forces the locomotion clip itself (`gait=2` and `3`), by the names the
    /// earlier engines use: `joaat("motionstate_walk")` and its siblings.
    /// Unchecked on this build.
    pub const FORCE_PED_MOTION_STATE: u64 = 0xB0A8_F235_0D76_9A2F;
    /// The ground under a point: the usual `groundZ` (teleports, bodyguards,
    /// parked cars).  The legs test lays its lines only on flat ground.
    pub const GET_GROUND_Z_AND_NORMAL_FOR_3D_COORD: u64 = 0x9CE6_1954_D5D6_3565;
    pub const MOTION_WALK: u64 = 0xD827_C3DB;
    pub const MOTION_RUN: u64 = 0xFFF7_E7A4;
    pub const MOTION_SPRINT: u64 = 0xBD88_17DB;
    pub const MOTION_IDLE: u64 = 0x9072_A713;
    // The legs test's probe and the guided ways (`gait=8`, `9`, `10`): the
    // movement orders a trainer gives in game, with its own arguments, and the
    // ped groups its bodyguards walk in.
    pub const CLEAR_PED_TASKS_IMMEDIATELY: u64 = 0x834C_DF67_555C_B075;
    pub const TASK_GO_TO_COORD_ANY_MEANS: u64 = 0x8705_C177_A43B_B734;
    pub const TASK_WANDER_STANDARD: u64 = 0xD8B0_95E4_4463_1F88;
    pub const TASK_FOLLOW_TO_OFFSET_OF_ENTITY: u64 = 0xCA84_7381_CFB5_1BD1;
    pub const CREATE_GROUP: u64 = 0xF011_E5C2_6FC8_F141;
    pub const REMOVE_GROUP: u64 = 0x8950_8FAC_714D_096F;
    pub const SET_PED_AS_GROUP_LEADER: u64 = 0xAB9A_0431_D587_E69F;
    pub const SET_PED_AS_GROUP_MEMBER: u64 = 0x9A24_CE4A_60CB_7F01;
    pub const REMOVE_PED_FROM_GROUP: u64 = 0x04EB_943D_128B_FF80;
    pub const IS_PED_GROUP_MEMBER: u64 = 0xCB98_EE6E_644F_E1C7;
    pub const SET_PED_CAN_TELEPORT_TO_GROUP_LEADER: u64 = 0x4C0D_B9B8_D1D0_BDBF;
    pub const GET_PED_GROUP_INDEX: u64 = 0x4B18_598A_0E9D_1ECC;
    pub const FREEZE_ENTITY_POSITION: u64 = 0x294E_68AB_8261_0485;
    // What a ped is, for the probe's log: who owns it and what it is doing.
    pub const IS_ENTITY_A_MISSION_ENTITY: u64 = 0xB24B_442E_EC7E_6F09;
    pub const GET_ENTITY_POPULATION_TYPE: u64 = 0x4928_47A4_521D_779D;
    pub const IS_PED_FLEEING: u64 = 0xC7E0_7B7D_4433_1FF4;
    pub const IS_PED_RAGDOLL: u64 = 0xA7E3_A4AA_B81B_1688;
    pub const IS_PED_IN_COMBAT: u64 = 0x9959_D871_B7A6_0E03;
    pub const IS_PED_USING_ANY_SCENARIO: u64 = 0x7F07_AEBC_A854_B5CF;
    pub const IS_PED_HUMAN: u64 = 0x566D_8862_467F_F9E2;
    pub const IS_ENTITY_IN_AIR: u64 = 0xB68D_FF49_7791_C813;
    /// The other orders' status names, both ways, as for the walk order:
    /// `joaat("SCRIPT_TASK_…")` and `joaat("TASK_…")`.
    pub const SCRIPT_TASK_ANY_MEANS_NAME: u64 = 0x9339_9E79;
    pub const TASK_ANY_MEANS_NAME: u64 = 0xF91D_F93B;
    // The push (`gait=12`, `13`): the Run Speed trick force, and what it
    // checks before it pushes (never in the air, where a push adds up).
    pub const APPLY_FORCE_TO_ENTITY: u64 = 0xCCC0_F63B_0EA1_70A2;
    pub const IS_PED_ON_FOOT: u64 = 0x4C80_A64D_FE01_1982;
    pub const IS_PED_FALLING: u64 = 0x0E3B_205C_046D_5EFD;
    pub const IS_PED_JUMPING: u64 = 0xFF5F_4068_3125_43A6;
    pub const IS_PED_CLIMBING: u64 = 0xB740_19DC_AC17_34B0;
    pub const IS_PED_VAULTING: u64 = 0x0A8C_F4A1_EE83_8F2E;
    pub const SCRIPT_TASK_WANDER_NAME: u64 = 0xBBA3_B7CA;
    pub const TASK_WANDER_NAME: u64 = 0xAF59_151A;
    pub const SCRIPT_TASK_FOLLOW_NAME: u64 = 0x3EF8_67F4;
    pub const TASK_FOLLOW_NAME: u64 = 0x2DF5_A6AC;
    pub const TASK_VEHICLE_DRIVE_TO_COORD: u64 = 0x9A62_8858_1D5D_55D0;
    pub const SET_PED_INTO_VEHICLE: u64 = 0x61E3_F9C2_08A4_F29D;
    pub const SET_BLOCKING_OF_NON_TEMPORARY_EVENTS: u64 = 0x9268_240B_6075_56B2;
    pub const SET_PED_CAN_PLAY_AMBIENT_ANIMS: u64 = 0x66DA_58F1_9C8C_2ECB;
    pub const SET_ENTITY_COLLISION: u64 = 0xF6BA_C473_0990_7DF6;
    pub const SET_VEHICLE_ENGINE_ON: u64 = 0x3465_D187_49B3_05EB;
    pub const IS_PED_IN_ANY_VEHICLE: u64 = 0xE2DA_35F4_6685_4298;
    /// The vehicle a ped is sitting in (`0` when it is on foot).
    pub const GET_VEHICLE_PED_IS_USING: u64 = 0xE5D1_5782_9F6B_52FE;
    pub const REQUEST_MODEL: u64 = 0x9DB9_03CF_05D7_01C5;
    pub const HAS_MODEL_LOADED: u64 = 0x622A_2E49_ED7C_4747;
    // Guns: what is in a hand, where a shot goes, and who it hurts.  Each of
    // these is a native a trainer calls in game.
    /// Writes the weapon in the ped's hands, as a hash, into the pointer given.
    pub const GET_CURRENT_PED_WEAPON: u64 = 0x465F_E2AB_C578_1BB4;
    /// TRUE while the ped is firing: the edge of it is what one round is.
    pub const IS_PED_SHOOTING: u64 = 0x32F8_0E5E_CB9E_97D7;
    /// The weapon's group, as `joaat("GROUP_…")`: which kind of gun it is.
    pub const GET_WEAPONTYPE_GROUP: u64 = 0xAE66_00DA_1235_EB35;
    /// The way the ped is facing: the line its shot goes down.
    pub const GET_ENTITY_FORWARD_VECTOR: u64 = 0xA44F_6468_DBED_263F;
    /// A synchronous line probe through the world: where a shot would land.
    pub const START_SHAPE_TEST_LOS: u64 = 0x5CE1_AA79_C886_F927;
    pub const GET_SHAPE_TEST_RESULT: u64 = 0xAEF7_04E2_1217_5383;
    /// One round, fired by this game, between two points and ignoring two
    /// entities the round must not count as a hit.
    pub const SHOOT_BULLET: u64 = 0xF485_D074_1C58_8BD1;
    pub const SET_ENTITY_HEALTH: u64 = 0x7420_54EA_53D8_9812;
    /// Puts a weapon the ped has just been given into its hands.
    pub const SET_CURRENT_PED_WEAPON: u64 = 0xAB68_83F3_5209_6D4D;
    /// The ammo a weapon of this kind feeds on, and filling it.
    pub const GET_PED_AMMO_TYPE: u64 = 0xCD94_608B_8015_2C74;
    pub const SET_PED_AMMO: u64 = 0xEE18_9281_A02E_1E0F;
    /// A weapon as an inventory item: what gives a puppet its gun.
    pub const GIVE_ITEM_TO_PED: u64 = 0xF6B9_0B9A_3B4F_8493;
    // The world one player owns: the clock, the sky and the police.
    pub const GET_CLOCK_HOURS: u64 = 0x3D4E_6E66_37D3_0DF7;
    pub const GET_CLOCK_MINUTES: u64 = 0x47DC_2440_B1E9_DDCE;
    pub const SET_CLOCK_TIME: u64 = 0x04D2_1127_C5AD_3A60;
    pub const GET_NEXT_WEATHER_TYPE_HASH_NAME: u64 = 0x09D5_557C_AEFD_E2C9;
    pub const SET_WEATHER_TYPE: u64 = 0x01F6_A4A5_A6E8_B0E5;
    pub const GET_PLAYER_WANTED_LEVEL: u64 = 0xF674_0262_543A_CD06;
    pub const CLEAR_PLAYER_WANTED_LEVEL: u64 = 0x6D73_8559_B1B4_6693;
    /// Raises only: the wanted level is cleared before it is set again.
    pub const VI_RAISE_PLAYER_WANTED_LEVEL: u64 = 0x88C9_7E5E_37D8_2C5F;
    // Story Co-op: cutscenes, dialogue, shared seats, and co-op damage.
    pub const IS_CINEMATIC_CAM_RENDERING: u64 = 0xCE55_2407_4083_87F8;
    pub const IS_SCREEN_FADED_OUT: u64 = 0x20D0_07B8_0AB8_D37F;
    #[allow(dead_code)]
    pub const IS_ENTITY_PLAYING_ANIM_SCENE: u64 = 0x44F2_0B4E_C549_384F;
    pub const IS_ANY_CONVERSATION_PLAYING: u64 = 0x0FE6_A190_5D35_3621;
    pub const IS_SCRIPTED_SPEECH_PLAYING: u64 = 0x338F_7B0B_3365_5E72;
    pub const GET_SEAT_PED_IS_USING: u64 = 0xDDD5_FF1A_B189_34A8;
    pub const IS_VEHICLE_SEAT_FREE: u64 = 0x355B_131B_1FAD_3E4E;
    pub const GET_VEHICLE_MAX_NUMBER_OF_PASSENGERS: u64 = 0xEA19_D1F9_563A_A0E3;
    pub const TASK_WARP_PED_INTO_VEHICLE: u64 = 0xEE3A_097B_6582_F6EB;
    pub const APPLY_DAMAGE_TO_PED: u64 = 0x29C0_E72B_968E_A831;
    // Maximum sync: camera aim, fades, 3D rotation, fire, sirens, engine health, death.
    pub const GET_GAMEPLAY_CAM_COORD: u64 = 0xF467_A691_A6AC_DFDF;
    pub const GET_GAMEPLAY_CAM_ROT: u64 = 0xA7D6_A859_FDAD_2D4A;
    pub const IS_GAMEPLAY_CAM_RENDERING: u64 = 0xB7CB_1BED_799F_158E;
    pub const IS_SCREEN_FADING_OUT: u64 = 0x1847_72FF_FD0C_6410;
    pub const IS_ENTITY_DEAD: u64 = 0x18AF_B445_82A4_E077;
    pub const GET_ENTITY_ROTATION: u64 = 0x3CD3_4B70_1F63_5079;
    pub const SET_ENTITY_ROTATION: u64 = 0x0121_BBE1_6337_CEB2;
    pub const IS_ENTITY_ON_FIRE: u64 = 0x31DA_83C1_E428_3C8E;
    pub const START_ENTITY_FIRE: u64 = 0x5BB2_97DD_3B23_8BE7;
    pub const STOP_ENTITY_FIRE: u64 = 0x3BF3_E167_7C6F_8AE2;
    pub const GET_RELATIONSHIP_BETWEEN_PEDS: u64 = 0xF150_8EDE_145A_52C5;
    pub const GET_ENTITY_PLAYER_IS_FREE_AIMING_AT: u64 = 0xF47C_F152_597E_83EE;
    pub const RESURRECT_PED: u64 = 0x7463_9FCA_8E43_717C;
    pub const EXPLODE_VEHICLE: u64 = 0x13A8_9628_8A23_1261;
    pub const GET_DRIVER_OF_VEHICLE: u64 = 0x9C81_75D8_D69C_4A3E;
    pub const GET_VEHICLE_ENGINE_HEALTH: u64 = 0xBC4D_DF7E_6F24_0053;
    pub const SET_VEHICLE_ENGINE_HEALTH: u64 = 0x74B9_AB10_7423_A466;
    pub const IS_VEHICLE_SIREN_ON: u64 = 0x2BD8_340A_7E06_12F6;
    pub const SET_VEHICLE_SIREN: u64 = 0x1B91_07B9_A2DD_FF65;
    // Story Co-op 2.1: projection, waypoint, posture, vehicle damage, explosions, objects, partner swap.
    pub const GET_SCREEN_COORD_FROM_WORLD_COORD: u64 = 0x3374_F139_34AF_2850;
    pub const IS_WAYPOINT_ACTIVE: u64 = 0x3954_A11B_DFD4_E440;
    pub const GET_WAYPOINT_COORDS: u64 = 0x3C08_78C4_D64C_F2F8;
    pub const IS_PED_DUCKING: u64 = 0x4A3A_1814_99F7_9EF6;
    pub const IS_PED_AIMING_FROM_COVER: u64 = 0x95CC_FF1A_C667_4ED8;
    pub const IS_PED_GOING_INTO_COVER: u64 = 0xC81A_652A_609A_243A;
    pub const IS_PED_RELOADING: u64 = 0x739B_A6AE_DB4E_FF39;
    pub const IS_AIM_CAM_ACTIVE: u64 = 0x46F6_1F88_9670_BA90;
    pub const TASK_DUCK: u64 = 0x6794_53DC_5EB4_A040;
    pub const TASK_RELOAD_WEAPON: u64 = 0xA946_32D2_9D2D_6E90;
    pub const IS_VEHICLE_TYRE_BURST: u64 = 0x0522_993D_5719_2214;
    pub const SET_VEHICLE_TYRE_BURST: u64 = 0x7EBE_F0D1_E7E8_8C8D;
    pub const IS_VEHICLE_DOOR_FULLY_OPEN: u64 = 0xC385_6EF8_851E_6EEB;
    pub const IS_VEHICLE_DOOR_BROKEN: u64 = 0xFD52_CBFD_1686_44A9;
    pub const SET_VEHICLE_DOOR_OPEN: u64 = 0x5B98_DBED_AAF3_1C6D;
    pub const SET_VEHICLE_DOOR_SHUT: u64 = 0xE02F_15F6_95C3_DB46;
    pub const SET_VEHICLE_DOOR_BROKEN: u64 = 0x5E39_287F_6999_30DF;
    pub const ADD_EXPLOSION: u64 = 0x6256_DACF_8290_A709;
    pub const ADD_OWNED_EXPLOSION: u64 = 0x9B2B_2FE9_27B5_6E85;
    pub const IS_EXPLOSION_IN_SPHERE: u64 = 0x27D3_446F_29D2_27B9;
    pub const IS_ENTITY_AN_OBJECT: u64 = 0x5C8A_0210_F5D8_5AB9;
    pub const VI_CHANGE_PLAYER_PED: u64 = 0x0AB7_68C9_0340_657C;
}

unsafe fn has_native(hook: &Hook, native: u64) -> bool {
    match hook.native_exists {
        Some(check) => unsafe { check(native) != 0 },
        None => true,
    }
}

unsafe fn world_entities(hook: &Hook, kind: i32, cap: usize) -> Vec<Entity> {
    let Some(get_all) = hook.world_get_all else { return Vec::new() };
    let mut buf = vec![Entity::default(); cap.max(1)];
    let n = unsafe { get_all(kind, buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 {
        return Vec::new();
    }
    buf.truncate((n as usize).min(buf.len()));
    buf.retain(Entity::valid);
    buf
}

unsafe fn read_hud_objective(hook: &Hook) -> String {
    let Some(get) = hook.hud_objective_get else { return String::new() };
    let mut buf = [0u8; 256];
    let n = unsafe { get(buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 {
        return String::new();
    }
    let len = (n as usize).min(buf.len() - 1);
    story::clip_objective(&String::from_utf8_lossy(&buf[..len]))
}

unsafe fn set_hud_objective(hook: &Hook, line: &str) {
    let Some(set) = hook.hud_objective else { return };
    if let Ok(text) = CString::new(line.replace('\0', "")) {
        unsafe { set(text.as_ptr() as *const u8, 0) };
    }
}

unsafe fn clear_hud_objective(hook: &Hook) {
    if let Some(clear) = hook.hud_objective_clear {
        unsafe { clear() };
    }
}

unsafe fn remove_marker(hook: &Hook, id: i32) {
    if id > 0
        && let Some(remove) = hook.map_marker_remove
    {
        unsafe { remove(id) };
    }
}

unsafe fn attach_marker(hook: &Hook, entity: Entity, style: u32, colour: u32) -> i32 {
    if !entity.valid() {
        return 0;
    }
    let Some(add) = hook.map_marker_add_for_entity else { return 0 };
    let id = unsafe { add(entity, style) };
    if id > 0
        && colour != 0
        && let Some(set_colour) = hook.map_marker_colour
    {
        unsafe { set_colour(id, colour) };
    }
    id
}

unsafe fn add_pos_marker(hook: &Hook, p: [f32; 3], style: u32, colour: u32, scale: f32) -> i32 {
    let Some(add) = hook.map_marker_add else { return 0 };
    let id = unsafe { add(Vec3::at(p), style) };
    if id > 0 {
        if colour != 0
            && let Some(set_colour) = hook.map_marker_colour
        {
            unsafe { set_colour(id, colour) };
        }
        if (scale - 1.0).abs() > 0.01
            && let Some(set_scale) = hook.map_marker_scale
        {
            unsafe { set_scale(id, scale) };
        }
    }
    id
}

unsafe fn move_pos_marker(hook: &Hook, id: i32, p: [f32; 3]) {
    if id > 0
        && let Some(mv) = hook.map_marker_move
    {
        unsafe { mv(id, Vec3::at(p)) };
    }
}

unsafe fn screen_coord(hook: &Hook, p: [f32; 3]) -> Option<(f32, f32)> {
    if !unsafe { has_native(hook, id::GET_SCREEN_COORD_FROM_WORLD_COORD) } {
        return None;
    }
    let [xy, z] = pack(p);
    let mut sx_buf = [0u64; 2];
    let mut sy_buf = [0u64; 2];
    let ok = unsafe {
        cell(
            hook,
            id::GET_SCREEN_COORD_FROM_WORLD_COORD,
            &[xy, z, sx_buf.as_mut_ptr() as u64, sy_buf.as_mut_ptr() as u64],
        )
    } & 0xFF
        != 0;
    if !ok {
        return None;
    }
    let sx = f32::from_bits(sx_buf[0] as u32);
    let sy = f32::from_bits(sy_buf[0] as u32);
    if (0.0..=1.0).contains(&sx) && (0.0..=1.0).contains(&sy) {
        Some((sx, sy))
    } else {
        None
    }
}

unsafe fn read_waypoint(hook: &Hook) -> Option<[f32; 3]> {
    if !unsafe { has_native(hook, id::IS_WAYPOINT_ACTIVE) }
        || !unsafe { has_native(hook, id::GET_WAYPOINT_COORDS) }
    {
        return None;
    }
    if unsafe { cell(hook, id::IS_WAYPOINT_ACTIVE, &[]) } & 0xFF == 0 {
        return None;
    }
    let ret = unsafe { call(hook, id::GET_WAYPOINT_COORDS, &[]) };
    if ret.is_null() {
        return None;
    }
    let p = unsafe { unpack([*ret, *ret.add(1)]) };
    if p.iter().all(|v| v.is_finite()) && (p[0] != 0.0 || p[1] != 0.0) {
        Some(p)
    } else {
        None
    }
}

unsafe fn read_radio(hook: &Hook) -> u32 {
    hook.radio_station_now.map(|f| unsafe { f() }).unwrap_or(0)
}

unsafe fn tune_radio(hook: &Hook, station: u32) {
    if let Some(tune) = hook.radio_station_tune {
        unsafe { tune(station) };
    }
}

unsafe fn read_wallet(hook: &Hook) -> i64 {
    hook.money_get.map(|f| unsafe { f(VH_MONEY_WALLET) }).unwrap_or(-1)
}

unsafe fn add_wallet(hook: &Hook, amount: i64) -> bool {
    if amount <= 0 {
        return false;
    }
    hook.money_add
        .is_some_and(|f| unsafe { f(VH_MONEY_WALLET, amount) != 0 })
}

unsafe fn read_weapon_ammo(hook: &Hook, ped: Entity, weapon: u32) -> Option<(i32, i32)> {
    if weapon == 0 {
        return None;
    }
    let get = hook.ped_ammo?;
    let mut buf = [VhAmmo::default(); 16];
    let n = unsafe { get(ped, buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 {
        return None;
    }
    let count = (n as usize).min(buf.len());
    buf[..count]
        .iter()
        .find(|a| a.weapon == weapon)
        .map(|a| (a.magazine_size, a.total))
}

unsafe fn sync_host_weapon_to_client(
    hook: &Hook,
    ped: Entity,
    weapon: u32,
    total_ammo: i32,
    force_equip: bool,
) -> bool {
    if weapon == 0 || !ped.valid() {
        return false;
    }
    let cur = unsafe { weapon_of(hook, ped) };
    if cur != weapon
        && let Some(give) = hook.give_weapon
    {
        if unsafe { give(ped, weapon) } == 0 {
            return false;
        }
        if force_equip {
            let [a, b] = ped.cells();
            unsafe { call(hook, id::SET_CURRENT_PED_WEAPON, &[a, b, u64::from(weapon), 1, 0, 0, 0, 0]) };
        }
    }
    if total_ammo > 0
        && let Some(set_ammo) = hook.ped_ammo_set
    {
        let (mag, _) = unsafe { read_weapon_ammo(hook, ped, weapon) }.unwrap_or((30, 0));
        let total = total_ammo.clamp(1, 9999);
        let rounds = mag.max(1).min(total);
        unsafe { set_ammo(ped, weapon, rounds, total) };
    }
    true
}

unsafe fn tyre_burst_mask(hook: &Hook, car: Entity) -> u8 {
    if !unsafe { has_native(hook, id::IS_VEHICLE_TYRE_BURST) } {
        return 0;
    }
    let [a, b] = car.cells();
    let mut mask = 0u8;
    for wheel in 0..6u32 {
        if unsafe { cell(hook, id::IS_VEHICLE_TYRE_BURST, &[a, b, u64::from(wheel), 0]) } & 0xFF != 0 {
            mask |= 1 << wheel;
        }
    }
    mask
}

unsafe fn apply_tyre_mask(hook: &Hook, car: Entity, mask: u8, prev: u8) {
    let newly = mask & !prev;
    if newly == 0 || !unsafe { has_native(hook, id::SET_VEHICLE_TYRE_BURST) } {
        return;
    }
    let [a, b] = car.cells();
    for wheel in 0..6u32 {
        if newly & (1 << wheel) != 0 {
            unsafe {
                call(
                    hook,
                    id::SET_VEHICLE_TYRE_BURST,
                    &[a, b, u64::from(wheel), 1, u64::from(1000.0f32.to_bits())],
                );
            }
        }
    }
}

unsafe fn door_open_mask(hook: &Hook, car: Entity) -> u8 {
    if !unsafe { has_native(hook, id::IS_VEHICLE_DOOR_FULLY_OPEN) } {
        return 0;
    }
    let [a, b] = car.cells();
    let mut mask = 0u8;
    for door in 0..6u32 {
        if unsafe { cell(hook, id::IS_VEHICLE_DOOR_FULLY_OPEN, &[a, b, u64::from(door)]) } & 0xFF != 0 {
            mask |= 1 << door;
        }
    }
    mask
}

unsafe fn door_broken_mask(hook: &Hook, car: Entity) -> u8 {
    if !unsafe { has_native(hook, id::IS_VEHICLE_DOOR_BROKEN) } {
        return 0;
    }
    let [a, b] = car.cells();
    let mut mask = 0u8;
    for door in 0..6u32 {
        if unsafe { cell(hook, id::IS_VEHICLE_DOOR_BROKEN, &[a, b, u64::from(door)]) } & 0xFF != 0 {
            mask |= 1 << door;
        }
    }
    mask
}

unsafe fn apply_door_masks(hook: &Hook, car: Entity, open: u8, broken: u8, prev_open: u8, prev_broken: u8) {
    let [a, b] = car.cells();
    let can_open = unsafe { has_native(hook, id::SET_VEHICLE_DOOR_OPEN) };
    let can_shut = unsafe { has_native(hook, id::SET_VEHICLE_DOOR_SHUT) };
    let can_break = unsafe { has_native(hook, id::SET_VEHICLE_DOOR_BROKEN) };
    for door in 0..6u32 {
        let bit = 1u8 << door;
        if broken & bit != 0 && prev_broken & bit == 0 && can_break {
            unsafe { call(hook, id::SET_VEHICLE_DOOR_BROKEN, &[a, b, u64::from(door), 1]) };
        } else if open & bit != 0 && prev_open & bit == 0 && can_open {
            unsafe { call(hook, id::SET_VEHICLE_DOOR_OPEN, &[a, b, u64::from(door), 0, 1]) };
        } else if open & bit == 0 && prev_open & bit != 0 && broken & bit == 0 && can_shut {
            unsafe { call(hook, id::SET_VEHICLE_DOOR_SHUT, &[a, b, u64::from(door), 1]) };
        }
    }
}

unsafe fn read_vehicle_plate(hook: &Hook, car: Entity) -> String {
    let Some(get) = hook.vehicle_plate_get else { return String::new() };
    let mut buf = [0u8; 16];
    if unsafe { get(car, buf.as_mut_ptr(), buf.len() as i32) } == 0 {
        return String::new();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim_end().to_string()
}

unsafe fn set_vehicle_plate(hook: &Hook, car: Entity, plate: &str) {
    let Some(set) = hook.vehicle_plate_set else { return };
    let clean: String = plate
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == ' ')
        .take(8)
        .collect();
    if !clean.is_empty()
        && let Ok(cstr) = CString::new(clean)
    {
        unsafe { set(car, cstr.as_ptr() as *const u8) };
    }
}

unsafe fn read_vehicle_parts(hook: &Hook, car: Entity) -> Vec<u32> {
    let Some(get) = hook.get_vehicle_parts else { return Vec::new() };
    let mut buf = [0u32; 24];
    let n = unsafe { get(car, buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 {
        return Vec::new();
    }
    buf[..(n as usize).min(buf.len())].to_vec()
}

unsafe fn apply_vehicle_parts(
    hook: &Hook,
    car: Entity,
    parts: &[u32],
    applied: &mut Vec<u32>,
    budget: usize,
) {
    let Some(add) = hook.add_vehicle_part else { return };
    let mut done = 0usize;
    for &part in parts {
        if done >= budget {
            break;
        }
        if part == 0 || applied.contains(&part) {
            continue;
        }
        let _ = unsafe { add(car, part) };
        applied.push(part);
        done += 1;
    }
}

unsafe fn read_worn_keys(hook: &Hook, ped: Entity) -> Vec<[u8; 12]> {
    let Some(get) = hook.ped_worn_keys else { return Vec::new() };
    let mut buf = [VhWornKey::default(); 24];
    let n = unsafe { get(ped, buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 {
        return Vec::new();
    }
    buf[..(n as usize).min(buf.len())]
        .iter()
        .filter(|w| w.has_key != 0)
        .map(|w| w.key)
        .collect()
}

unsafe fn read_posture_flags(hook: &Hook, ped: Entity) -> u8 {
    let [a, b] = ped.cells();
    let mut pf = 0u8;
    if unsafe { has_native(hook, id::IS_PED_DUCKING) }
        && unsafe { cell(hook, id::IS_PED_DUCKING, &[a, b]) } & 0xFF != 0
    {
        pf |= PF_CROUCH;
    }
    let in_cover = (unsafe { has_native(hook, id::IS_PED_AIMING_FROM_COVER) }
        && unsafe { cell(hook, id::IS_PED_AIMING_FROM_COVER, &[a, b]) } as i32 != 0)
        || (unsafe { has_native(hook, id::IS_PED_GOING_INTO_COVER) }
            && unsafe { cell(hook, id::IS_PED_GOING_INTO_COVER, &[a, b]) } as i32 != 0);
    if in_cover {
        pf |= PF_COVER;
    }
    if unsafe { has_native(hook, id::IS_PED_RELOADING) }
        && unsafe { cell(hook, id::IS_PED_RELOADING, &[a, b]) } & 0xFF != 0
    {
        pf |= PF_RELOAD;
    }
    if unsafe { has_native(hook, id::IS_AIM_CAM_ACTIVE) }
        && unsafe { cell(hook, id::IS_AIM_CAM_ACTIVE, &[]) } & 0xFF != 0
    {
        pf |= PF_AIMING;
    }
    pf
}

unsafe fn sync_puppet_posture(hook: &Hook, puppet: &mut Puppet, pf: u8, now: Instant) {
    if puppet.dead || puppet.ride.is_some() || !puppet.entity.valid() {
        return;
    }
    let [a, b] = puppet.entity.cells();
    if pf & (PF_DOWNED | PF_CROUCH) != 0
        && now >= puppet.duck_at
        && unsafe { has_native(hook, id::TASK_DUCK) }
    {
        puppet.duck_at = now + Duration::from_millis(1500);
        unsafe { call(hook, id::TASK_DUCK, &[a, b, 2000]) };
    }
    let reloading = pf & PF_RELOAD != 0;
    if reloading
        && !puppet.was_reload
        && now >= puppet.reload_at
        && unsafe { has_native(hook, id::TASK_RELOAD_WEAPON) }
    {
        puppet.reload_at = now + Duration::from_secs(2);
        unsafe { call(hook, id::TASK_RELOAD_WEAPON, &[a, b, 1]) };
    }
    puppet.was_reload = reloading;
}

unsafe fn spawn_explosion(hook: &Hook, owner: Option<Entity>, pos: [f32; 3], kind: i32, scale: f32) {
    let [xy, z] = pack(pos);
    let sc = u64::from(scale.clamp(0.2, 4.0).to_bits());
    let shake = u64::from(0.5f32.to_bits());
    if let Some(ped) = owner
        && unsafe { has_native(hook, id::ADD_OWNED_EXPLOSION) }
    {
        let [pa, pb] = ped.cells();
        unsafe { call(hook, id::ADD_OWNED_EXPLOSION, &[pa, pb, xy, z, u64::from(kind as u32), sc, 1, 0, shake]) };
    } else if unsafe { has_native(hook, id::ADD_EXPLOSION) } {
        unsafe { call(hook, id::ADD_EXPLOSION, &[xy, z, u64::from(kind as u32), sc, 1, 0, shake]) };
    }
}

unsafe fn seat_of(hook: &Hook, ped: Entity) -> i32 {
    if !unsafe { has_native(hook, id::GET_SEAT_PED_IS_USING) } {
        return -1;
    }
    let [a, b] = ped.cells();
    unsafe { cell(hook, id::GET_SEAT_PED_IS_USING, &[a, b]) as u32 as i32 }
}

unsafe fn max_passengers(hook: &Hook, car: Entity) -> i32 {
    if !unsafe { has_native(hook, id::GET_VEHICLE_MAX_NUMBER_OF_PASSENGERS) } {
        return 3;
    }
    let [v, w] = car.cells();
    (unsafe { cell(hook, id::GET_VEHICLE_MAX_NUMBER_OF_PASSENGERS, &[v, w]) } as u32 as i32).clamp(0, 12)
}

unsafe fn seat_free(hook: &Hook, car: Entity, seat: i32) -> bool {
    if !unsafe { has_native(hook, id::IS_VEHICLE_SEAT_FREE) } {
        return false;
    }
    let [v, w] = car.cells();
    unsafe { cell(hook, id::IS_VEHICLE_SEAT_FREE, &[v, w, seat as i64 as u64]) & 0xFF != 0 }
}

unsafe fn find_free_passenger_seat(hook: &Hook, car: Entity, preferred: i32) -> Option<i32> {
    let mp = unsafe { max_passengers(hook, car) }.max(3);
    if preferred >= 0 && preferred < mp && unsafe { seat_free(hook, car, preferred) } {
        return Some(preferred);
    }
    for seat in 0..mp {
        if unsafe { seat_free(hook, car, seat) } {
            return Some(seat);
        }
    }
    None
}

unsafe fn warp_into(hook: &Hook, ped: Entity, car: Entity, seat: i32) {
    let [a, b] = ped.cells();
    let [v, w] = car.cells();
    if unsafe { has_native(hook, id::TASK_WARP_PED_INTO_VEHICLE) } {
        unsafe { call(hook, id::TASK_WARP_PED_INTO_VEHICLE, &[a, b, v, w, seat as i64 as u64]) };
    } else {
        unsafe { sit_in(hook, ped, car, seat) };
    }
}

unsafe fn show_toast(hook: &Hook, line: &str, seconds: f32) {
    let Some(notice) = hook.hud_notice else { return };
    if let Ok(text) = CString::new(line.replace('\0', "")) {
        unsafe { notice(VH_NOTICE_TOAST, text.as_ptr() as *const u8, seconds.clamp(1.0, 60.0)) };
    }
}

unsafe fn entity_rot(hook: &Hook, e: Entity) -> [f32; 3] {
    if !e.valid() || !unsafe { has_native(hook, id::GET_ENTITY_ROTATION) } {
        return [0.0; 3];
    }
    let [a, b] = e.cells();
    let ret = unsafe { call(hook, id::GET_ENTITY_ROTATION, &[a, b, 2]) };
    if ret.is_null() {
        return [0.0; 3];
    }
    let r = unsafe { unpack([*ret, *ret.add(1)]) };
    if r.iter().all(|v| v.is_finite()) { r } else { [0.0; 3] }
}

unsafe fn set_entity_rot(hook: &Hook, e: Entity, rot: [f32; 3]) {
    if !e.valid() || !rot.iter().all(|v| v.is_finite()) || !unsafe { has_native(hook, id::SET_ENTITY_ROTATION) } {
        return;
    }
    let [a, b] = e.cells();
    let [rxy, rz] = pack(rot);
    unsafe { call(hook, id::SET_ENTITY_ROTATION, &[a, b, rxy, rz, 2, 1]) };
}

unsafe fn engine_health(hook: &Hook, car: Entity) -> f32 {
    if !car.valid() || !unsafe { has_native(hook, id::GET_VEHICLE_ENGINE_HEALTH) } {
        return 1000.0;
    }
    let [v, w] = car.cells();
    let hp = f32::from_bits(unsafe { cell(hook, id::GET_VEHICLE_ENGINE_HEALTH, &[v, w]) } as u32);
    if hp.is_finite() { hp } else { 1000.0 }
}

unsafe fn set_engine_health(hook: &Hook, car: Entity, hp: f32) {
    if !car.valid() || !hp.is_finite() || !unsafe { has_native(hook, id::SET_VEHICLE_ENGINE_HEALTH) } {
        return;
    }
    let [v, w] = car.cells();
    unsafe { call(hook, id::SET_VEHICLE_ENGINE_HEALTH, &[v, w, u64::from(hp.clamp(-100.0, 1000.0).to_bits())]) };
}

unsafe fn siren_on(hook: &Hook, car: Entity) -> bool {
    if !car.valid() || !unsafe { has_native(hook, id::IS_VEHICLE_SIREN_ON) } {
        return false;
    }
    let [v, w] = car.cells();
    unsafe { cell(hook, id::IS_VEHICLE_SIREN_ON, &[v, w]) & 0xFF != 0 }
}

unsafe fn set_siren(hook: &Hook, car: Entity, on: bool) {
    if !car.valid() || !unsafe { has_native(hook, id::SET_VEHICLE_SIREN) } {
        return;
    }
    let [v, w] = car.cells();
    unsafe { call(hook, id::SET_VEHICLE_SIREN, &[v, w, u64::from(on)]) };
}

unsafe fn on_fire(hook: &Hook, e: Entity) -> bool {
    if !e.valid() || !unsafe { has_native(hook, id::IS_ENTITY_ON_FIRE) } {
        return false;
    }
    let [a, b] = e.cells();
    unsafe { cell(hook, id::IS_ENTITY_ON_FIRE, &[a, b]) & 0xFF != 0 }
}

unsafe fn set_fire(hook: &Hook, e: Entity, on: bool) {
    if !e.valid() {
        return;
    }
    let [a, b] = e.cells();
    if on {
        if unsafe { has_native(hook, id::START_ENTITY_FIRE) } {
            unsafe { call(hook, id::START_ENTITY_FIRE, &[a, b, u64::from(0.5f32.to_bits()), 1, 0]) };
        }
    } else if unsafe { has_native(hook, id::STOP_ENTITY_FIRE) } {
        unsafe { call(hook, id::STOP_ENTITY_FIRE, &[a, b, 0, 0]) };
    }
}

unsafe fn is_dead(hook: &Hook, e: Entity) -> bool {
    if !e.valid() {
        return false;
    }
    let [a, b] = e.cells();
    if unsafe { has_native(hook, id::IS_ENTITY_DEAD) }
        && (unsafe { cell(hook, id::IS_ENTITY_DEAD, &[a, b]) } & 0xFF != 0)
    {
        return true;
    }
    unsafe { dead_or_dying(hook, e) }
}

unsafe fn occupied_passenger_mask(hook: &Hook, car: Entity, mp: i32) -> u8 {
    let mut mask = 0u8;
    for seat in 0..mp.clamp(0, 8) {
        if !unsafe { seat_free(hook, car, seat) } {
            mask |= 1 << seat;
        }
    }
    mask
}

unsafe fn cam_aim_ray(hook: &Hook, ped_pos: [f32; 3]) -> Option<([f32; 3], [f32; 3])> {
    if !unsafe { has_native(hook, id::GET_GAMEPLAY_CAM_COORD) && has_native(hook, id::GET_GAMEPLAY_CAM_ROT) } {
        return None;
    }
    let c_ret = unsafe { call(hook, id::GET_GAMEPLAY_CAM_COORD, &[]) };
    let r_ret = unsafe { call(hook, id::GET_GAMEPLAY_CAM_ROT, &[2]) };
    if c_ret.is_null() || r_ret.is_null() {
        return None;
    }
    let cam_pos = unsafe { unpack([*c_ret, *c_ret.add(1)]) };
    let rot_deg = unsafe { unpack([*r_ret, *r_ret.add(1)]) };
    if !cam_pos.iter().all(|v| v.is_finite()) || !rot_deg.iter().all(|v| v.is_finite()) {
        return None;
    }
    if apart(cam_pos, ped_pos) > 25.0 {
        return None;
    }
    let rx = rot_deg[0].to_radians();
    let rz = rot_deg[2].to_radians();
    let cos_x = rx.cos();
    let dir = [-rz.sin() * cos_x, rz.cos() * cos_x, rx.sin()];
    let len = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
    if len < 0.01 {
        return None;
    }
    Some((cam_pos, [dir[0] / len, dir[1] / len, dir[2] / len]))
}

unsafe fn free_aim_entity(hook: &Hook) -> Option<Entity> {
    if !unsafe { has_native(hook, id::GET_ENTITY_PLAYER_IS_FREE_AIMING_AT) } {
        return None;
    }
    let mut buf = [0u64; 2];
    let ok = unsafe {
        cell(
            hook,
            id::GET_ENTITY_PLAYER_IS_FREE_AIMING_AT,
            &[0, buf.as_mut_ptr() as u64],
        )
    };
    let e = Entity { a: buf[0], b: buf[1] };
    (ok & 0xFF != 0 && e.valid()).then_some(e)
}

fn lerp_deg(a: f32, b: f32, k: f32) -> f32 {
    let delta = (b - a + 180.0).rem_euclid(360.0) - 180.0;
    a + delta * k
}

unsafe fn call(hook: &Hook, native: u64, cells: &[u64]) -> *mut u64 {
    unsafe {
        (hook.native_init)(native);
        for cell in cells {
            (hook.native_push)(*cell);
        }
        (hook.native_call)()
    }
}

unsafe fn cell(hook: &Hook, native: u64, cells: &[u64]) -> u64 {
    let ret = unsafe { call(hook, native, cells) };
    if ret.is_null() {
        0
    } else {
        unsafe { *ret }
    }
}

unsafe fn entity_of(hook: &Hook, native: u64, args: &[u64]) -> Entity {
    let ret = unsafe { call(hook, native, args) };
    if ret.is_null() {
        Entity::default()
    } else {
        unsafe { Entity { a: *ret, b: *ret.add(1) } }
    }
}

unsafe fn coords(hook: &Hook, e: Entity) -> [f32; 3] {
    let [a, b] = e.cells();
    let ret = unsafe { call(hook, id::GET_ENTITY_COORDS, &[a, b, 0]) };
    if ret.is_null() {
        return [0.0; 3];
    }
    unsafe {
        let xy = *ret;
        let z = *ret.add(1);
        [
            f32::from_bits(xy as u32),
            f32::from_bits((xy >> 32) as u32),
            f32::from_bits(z as u32),
        ]
    }
}

unsafe fn heading(hook: &Hook, e: Entity) -> f32 {
    let [a, b] = e.cells();
    let bits = unsafe { cell(hook, id::GET_ENTITY_HEADING, &[a, b]) } as u32;
    f32::from_bits(bits)
}

unsafe fn health(hook: &Hook, e: Entity) -> i32 {
    let [a, b] = e.cells();
    unsafe { cell(hook, id::GET_ENTITY_HEALTH, &[a, b]) as u32 as i32 }
}

unsafe fn dead_or_dying(hook: &Hook, e: Entity) -> bool {
    let [a, b] = e.cells();
    unsafe { cell(hook, id::IS_PED_DEAD_OR_DYING, &[a, b, 0]) & 0xFF != 0 }
}

unsafe fn exists(hook: &Hook, e: Entity) -> bool {
    let [a, b] = e.cells();
    unsafe { cell(hook, id::DOES_ENTITY_EXIST, &[a, b]) & 0xFF != 0 }
}

/// Puts a ped exactly where the packet says it is.  `NO_OFFSET` is the native
/// that places the entity's own origin (a ped's feet) instead of its centre,
/// and the velocity is zeroed so gravity and momentum do not fight the packet:
/// with the offset native the ped sat its own height above the ground for ever.
unsafe fn place(hook: &Hook, e: Entity, p: [f32; 3]) {
    let [a, b] = e.cells();
    let xy = (p[0].to_bits() as u64) | ((p[1].to_bits() as u64) << 32);
    let zw = p[2].to_bits() as u64;
    unsafe {
        call(
            hook,
            id::SET_ENTITY_COORDS_NO_OFFSET,
            &[a, b, xy, zw, 0, 0, 0, NO_RADIUS],
        );
        // `SET_ENTITY_VELOCITY` takes a whole vector, which is two cells (x
        // and y in the first, z in the second, as `pack` lays them out): with
        // the z cell missing the engine read whatever the previous native had
        // left and launched the ped, and a third cell is one too many.
        call(hook, id::SET_ENTITY_VELOCITY, &[a, b, 0, 0]);
    }
}

/// Puts a ped on the spot it is drawn at *and* gives it the velocity that spot
/// implies.  A ped placed with its velocity zeroed is a ped the engine reads as
/// standing, so it plays its idle clip while it slides along; the walk task is
/// not enough on its own, because the engine blends the gait from the movement
/// it sees.  Between two placements the engine then moves the ped by that same
/// velocity, which is the motion the following placement repeats.
unsafe fn carry(hook: &Hook, e: Entity, p: [f32; 3], v: [f32; 3]) {
    let [a, b] = e.cells();
    let xy = (p[0].to_bits() as u64) | ((p[1].to_bits() as u64) << 32);
    let zw = p[2].to_bits() as u64;
    let vxy = (v[0].to_bits() as u64) | ((v[1].to_bits() as u64) << 32);
    unsafe {
        call(hook, id::SET_ENTITY_COORDS_NO_OFFSET, &[a, b, xy, zw, 0, 0, 0, NO_RADIUS]);
        call(hook, id::SET_ENTITY_VELOCITY, &[a, b, vxy, v[2].to_bits() as u64]);
    }
}

/// The last cell of `SET_ENTITY_COORDS_NO_OFFSET`: the native takes three flags
/// *and a float* after the position (`Entity, Vector3, BOOL, BOOL, BOOL,
/// float` in ViceHook's `natives.h`), and a trainer passes `-1.0` there in every
/// call it makes.  With the cell missing the engine read whatever the previous
/// native had pushed.
const NO_RADIUS: u64 = (-1.0f32).to_bits() as u64;

/// [`carry`] for a ped that is walking on a task: the same placement, with the
/// native's first two flags set.  They are the engine's "keep the tasks" and
/// "keep the IK" (the order the earlier engines have, and the values a trainer's
/// own per-frame placement of a running ped uses: `TRUE, TRUE, FALSE, -1.0`).
/// With them at `0` every placement throws the ped's tasks away, which is why a
/// double that was given a walk *and* placed once per frame never took a step.
unsafe fn carry_walking(hook: &Hook, e: Entity, p: [f32; 3], v: [f32; 3]) {
    let [a, b] = e.cells();
    let xy = (p[0].to_bits() as u64) | ((p[1].to_bits() as u64) << 32);
    let zw = p[2].to_bits() as u64;
    let vxy = (v[0].to_bits() as u64) | ((v[1].to_bits() as u64) << 32);
    unsafe {
        call(hook, id::SET_ENTITY_COORDS_NO_OFFSET, &[a, b, xy, zw, 1, 1, 0, NO_RADIUS]);
        call(hook, id::SET_ENTITY_VELOCITY, &[a, b, vxy, v[2].to_bits() as u64]);
    }
}

/// [`carry_walking`] without the velocity: the placement alone (`gait=5`), for
/// a ped whose own task is what moves it between two frames.
unsafe fn place_walking(hook: &Hook, e: Entity, p: [f32; 3]) {
    let [a, b] = e.cells();
    let xy = (p[0].to_bits() as u64) | ((p[1].to_bits() as u64) << 32);
    let zw = p[2].to_bits() as u64;
    unsafe {
        call(hook, id::SET_ENTITY_COORDS_NO_OFFSET, &[a, b, xy, zw, 1, 1, 0, NO_RADIUS]);
    }
}

/// Ends the ped's tasks, so a peer who stopped is left standing.
unsafe fn clear_tasks(hook: &Hook, ped: Entity) {
    let [a, b] = ped.cells();
    unsafe { call(hook, id::CLEAR_PED_TASKS, &[a, b, 0, 0]) };
}

/// Lets a double keep the task it is given: nothing in the street may replace
/// it, and the engine does not drop it when the script that gave it moves on.
unsafe fn keep_task(hook: &Hook, ped: Entity) {
    let [a, b] = ped.cells();
    unsafe { call(hook, id::SET_PED_KEEP_TASK, &[a, b, 1]) };
}

/// The last two cells of a walk task and its time limit, as each way of giving
/// legs passes them.  The game's own name for the last float is not known; it
/// is the one the native tests passes `0.0` in and this mod's own street walk
/// (`task_walk`, the walk that plays on the host's pedestrians) `0.5`.  With
/// `0.0` (`gait=7`, the first patches) the task was never seen running on a
/// double in one game: status 7 from the first frame, blend ratio `0.00`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct WalkCells {
    time: u64,
    last: f32,
}

/// The walk order with no time limit (`-1`, never warp), for the probe.
const FOREVER: WalkCells = WalkCells { time: 0xFFFF_FFFF, last: 0.5 };

/// What each `gait` passes: `6` is exactly the street walk's own cells.
fn walk_cells(mode: u8) -> WalkCells {
    match mode {
        6 => WalkCells { time: 3_000, last: 0.5 },
        7 => WalkCells { time: 20_000, last: 0.0 },
        _ => WalkCells { time: 20_000, last: 0.5 },
    }
}

/// The walk a double is given: `TASK_GO_STRAIGHT_TO_COORD`, the move-blend
/// ratio itself (1 walks, 2 runs, 3 sprints), the time limit and the last cell
/// of [`walk_cells`], the rest as both the native tests and the street walk pass
/// them.
unsafe fn task_stride(hook: &Hook, ped: Entity, to: [f32; 3], blend: f32, cells: WalkCells) {
    let [a, b] = ped.cells();
    unsafe {
        call(
            hook,
            id::TASK_GO_STRAIGHT_TO_COORD,
            &[
                a,
                b,
                u64::from(to[0].to_bits()),
                u64::from(to[1].to_bits()),
                u64::from(to[2].to_bits()),
                u64::from(blend.to_bits()),
                cells.time,
                0,
                0,
                u64::from(0.5f32.to_bits()),
                u64::from(cells.last.to_bits()),
                0,
            ],
        );
    }
}

/// The walk task's status on `ped` right now, under the name the engine files
/// script tasks by: `0` or `1` is a walk that runs, `7` none.
unsafe fn walk_status(hook: &Hook, ped: Entity) -> u32 {
    let [a, b] = ped.cells();
    unsafe { cell(hook, id::GET_SCRIPT_TASK_STATUS, &[a, b, id::SCRIPT_TASK_WALK_NAME, 0]) as u32 }
}

/// Forces the ped's locomotion state, for `gait=2` and `3`.
unsafe fn force_motion(hook: &Hook, ped: Entity, state: u64) {
    let [a, b] = ped.cells();
    unsafe { call(hook, id::FORCE_PED_MOTION_STATE, &[a, b, state, 0, 0, 0]) };
}

/// What the engine says a double is doing, for the log: its own speed, whether
/// it calls that walking or running, the blend ratio it wants, and the status
/// of the order it is on under the two names an order may be filed by.
unsafe fn gait_report(hook: &Hook, ped: Entity, names: (u64, u64)) -> String {
    let [a, b] = ped.cells();
    unsafe {
        let (speed, mbr, walk, run, sprint) = gait_now(hook, ped);
        let task = cell(hook, id::GET_SCRIPT_TASK_STATUS, &[a, b, names.0, 0]) as u32;
        let plain = cell(hook, id::GET_SCRIPT_TASK_STATUS, &[a, b, names.1, 0]) as u32;
        format!(
            "engine {speed:.2} m/s walk={} run={} sprint={} mbr={mbr:.2} task={task} (plain name {plain})",
            u8::from(walk),
            u8::from(run),
            u8::from(sprint)
        )
    }
}

/// The engine's own speed of a ped, the move-blend ratio it wants, and whether
/// it calls that walking, running or sprinting.
unsafe fn gait_now(hook: &Hook, ped: Entity) -> (f32, f32, bool, bool, bool) {
    let [a, b] = ped.cells();
    unsafe {
        (
            f32::from_bits(cell(hook, id::GET_ENTITY_SPEED, &[a, b]) as u32),
            f32::from_bits(cell(hook, id::GET_PED_DESIRED_MOVE_BLEND_RATIO, &[a, b]) as u32),
            cell(hook, id::IS_PED_WALKING, &[a, b]) & 0xFF != 0,
            cell(hook, id::IS_PED_RUNNING, &[a, b]) & 0xFF != 0,
            cell(hook, id::IS_PED_SPRINTING, &[a, b]) & 0xFF != 0,
        )
    }
}

/// The status of an order on `ped` under its two names.
unsafe fn status_of(hook: &Hook, ped: Entity, names: (u64, u64)) -> (u32, u32) {
    let [a, b] = ped.cells();
    unsafe {
        (
            cell(hook, id::GET_SCRIPT_TASK_STATUS, &[a, b, names.0, 0]) as u32,
            cell(hook, id::GET_SCRIPT_TASK_STATUS, &[a, b, names.1, 0]) as u32,
        )
    }
}

/// The names the order a `gait` gives is filed by: the follow order for the
/// guided ways, the walk order for the rest.
fn status_names(mode: u8) -> (u64, u64) {
    if legs::guided(mode) {
        (id::SCRIPT_TASK_FOLLOW_NAME, id::TASK_FOLLOW_NAME)
    } else {
        (id::SCRIPT_TASK_WALK_NAME, id::TASK_WALK_NAME)
    }
}

/// The names the order a trial of the probe gives is filed by.
fn trial_names(trial: legs::Trial) -> (u64, u64) {
    match trial {
        legs::Trial::Straight
        | legs::Trial::ClearedStraight
        | legs::Trial::StraightForever
        | legs::Trial::Street => {
            (id::SCRIPT_TASK_WALK_NAME, id::TASK_WALK_NAME)
        }
        legs::Trial::AnyMeans => (id::SCRIPT_TASK_ANY_MEANS_NAME, id::TASK_ANY_MEANS_NAME),
        legs::Trial::Wander => (id::SCRIPT_TASK_WANDER_NAME, id::TASK_WANDER_NAME),
        legs::Trial::FollowPlayer => (id::SCRIPT_TASK_FOLLOW_NAME, id::TASK_FOLLOW_NAME),
    }
}

/// Ends every task a ped has at once: what a trainer does to each bodyguard it
/// spawns before it gives it anything ("a ped created into gunfire is already
/// fleeing by the time we get the handle").
unsafe fn clear_now(hook: &Hook, ped: Entity) {
    let [a, b] = ped.cells();
    unsafe { call(hook, id::CLEAR_PED_TASKS_IMMEDIATELY, &[a, b, 0, 0]) };
}

/// `TASK_GO_TO_COORD_ANY_MEANS`, with the arguments the native tests gives it
/// (`goto`): no vehicle, no flags, `-1.0` last.
unsafe fn task_any_means(hook: &Hook, ped: Entity, to: [f32; 3], blend: f32) {
    let [a, b] = ped.cells();
    let [xy, z] = pack(to);
    unsafe {
        call(
            hook,
            id::TASK_GO_TO_COORD_ANY_MEANS,
            &[a, b, xy, z, u64::from(blend.to_bits()), 0, 0, 0, 0, u64::from((-1.0f32).to_bits())],
        );
    }
}

/// `TASK_WANDER_STANDARD`, with the arguments the native tests gives it.
unsafe fn task_wander(hook: &Hook, ped: Entity) {
    let [a, b] = ped.cells();
    unsafe { call(hook, id::TASK_WANDER_STANDARD, &[a, b, u64::from(10.0f32.to_bits()), 10]) };
}

/// `TASK_FOLLOW_TO_OFFSET_OF_ENTITY`, with the arguments a trainer gives its
/// bodyguards (`engine_vicehook.cpp`, `ped::follow`): `offset` from `leader`
/// in its own frame, at the move-blend ratio `blend`, for as long as it takes
/// (`-1`), stopping within 0.75 m, and following on after it has arrived.
unsafe fn task_follow(hook: &Hook, ped: Entity, leader: Entity, offset: [f32; 3], blend: f32) {
    let [a, b] = ped.cells();
    let [la, lb] = leader.cells();
    let [xy, z] = pack(offset);
    unsafe {
        call(
            hook,
            id::TASK_FOLLOW_TO_OFFSET_OF_ENTITY,
            &[
                a,
                b,
                la,
                lb,
                xy,
                z,
                u64::from(blend.to_bits()),
                u64::from((-1i32) as u32),
                u64::from(0.75f32.to_bits()),
                1,
                0,
                0,
                0,
                0,
            ],
        );
    }
}

/// What a ped is, in a few words, for the probe's log: whether it is a
/// mission entity, its population type, and anything the engine says it is
/// busy with that would come before an order.
unsafe fn ped_state(hook: &Hook, ped: Entity) -> String {
    let [a, b] = ped.cells();
    let flag = |native: u64, rest: &[u64]| -> u8 {
        let mut cells = vec![a, b];
        cells.extend_from_slice(rest);
        u8::from(unsafe { cell(hook, native, &cells) } & 0xFF != 0)
    };
    let pop = unsafe { cell(hook, id::GET_ENTITY_POPULATION_TYPE, &[a, b]) } as u32;
    format!(
        "mission entity={} population 0x{pop:08X} fleeing={} ragdoll={} in combat={} in a scenario={} in the air={} human={}",
        flag(id::IS_ENTITY_A_MISSION_ENTITY, &[]),
        flag(id::IS_PED_FLEEING, &[]),
        flag(id::IS_PED_RAGDOLL, &[]),
        flag(id::IS_PED_IN_COMBAT, &[0, 0]),
        flag(id::IS_PED_USING_ANY_SCENARIO, &[0]),
        flag(id::IS_ENTITY_IN_AIR, &[]),
        flag(id::IS_PED_HUMAN, &[]),
    )
}

// ---- The hidden guide (`gait=8`, `9`, `10`) ----------------------------------
//
// trainer bodyguards walk under larp, where the walk order is refused: they
// are given its follow order after the player and are members of the player's
// ped group.  A double has no player to follow, so it is given one: a ped of
// its own, hidden, frozen and without collision, put a couple of metres ahead
// of where the double is drawn, every frame.  The double follows it on the
// same order (`8`, `9`), or as the leader of a ped group of their own (`10`).

/// The model a guide is made of: a street model, as trainer bodyguards are.
/// Nobody sees it.
const GUIDE_MODEL: &str = "g_m_m_guardia_00";

/// A double's hidden guide.
struct Guide {
    ped: Entity,
    /// The ped group the double is in behind it (`gait=10`).
    group: Option<Entity>,
    /// Where it was last put.
    put: [f32; 3],
    /// The pace the double was last ordered after it at (`8`, `9`), and when.
    pace: Option<Pace>,
    at: Instant,
    /// When the order is next checked to still be on (see [`GUIDE_CHECK`]),
    /// and since when the peer has been moving without a stop.
    check: Instant,
    moving: Option<Instant>,
    /// `gait=12`: how far ahead it goes at each pace (it adapts, see
    /// `legs::lead_step`), the last frame it was led, and since when the
    /// double has stood short of its standing peer's spot.
    leads: [f32; 3],
    last: Option<Instant>,
    still: Option<Instant>,
    /// `gait=14`: the pace the peer was last seen at, and since when.
    steady: Option<(Pace, Instant)>,
    /// `gait=16`: the run or sprint the double was last started into.
    started: Option<Pace>,
}

/// How often a double following its guide is checked to still be walking,
/// while its peer moves: an order the game has dropped is given again.  A peer
/// that has just set off is not checked: its double has not stepped yet.
const GUIDE_CHECK: Duration = Duration::from_secs(3);
const GUIDE_SET_OFF: Duration = Duration::from_secs(1);

/// What makes a guide invisible and keeps it out of the world's way: a trainer's
/// own way of hiding a ped (`game.cpp`, `hide`), and nothing it could react to.
unsafe fn hide_guide(hook: &Hook, ped: Entity) {
    let [a, b] = ped.cells();
    unsafe {
        call(hook, id::SET_ENTITY_AS_MISSION_ENTITY, &[a, b, 1, 1]);
        call(hook, id::SET_ENTITY_VISIBLE, &[a, b, 0]);
        call(hook, id::SET_ENTITY_COLLISION, &[a, b, 0, 0, 0]);
        call(hook, id::FREEZE_ENTITY_POSITION, &[a, b, 1]);
        call(hook, id::SET_ENTITY_INVINCIBLE, &[a, b, 1]);
        call(hook, id::SET_BLOCKING_OF_NON_TEMPORARY_EVENTS, &[a, b, 1]);
    }
}

/// Puts the guide at `p`, facing `h`.  It is frozen, so nothing but this
/// moves it.
unsafe fn put_guide(hook: &Hook, ped: Entity, p: [f32; 3], h: f32) {
    let [a, b] = ped.cells();
    let [xy, z] = pack(p);
    unsafe {
        call(hook, id::SET_ENTITY_COORDS_NO_OFFSET, &[a, b, xy, z, 0, 0, 0, NO_RADIUS]);
        call(hook, id::SET_ENTITY_HEADING, &[a, b, u64::from(h.to_bits())]);
    }
}

/// A ped group led by `leader` with `member` in it, the way a trainer's
/// bodyguards join the player's: no teleporting to the leader (the pop that
/// looks like a respawn).  `None` when the game gives no group.
unsafe fn make_group(hook: &Hook, leader: Entity, member: Entity) -> Option<Entity> {
    let group = unsafe { entity_of(hook, id::CREATE_GROUP, &[0]) };
    if !group.valid() {
        return None;
    }
    let [la, lb] = leader.cells();
    let [ma, mb] = member.cells();
    let [ga, gb] = group.cells();
    unsafe {
        call(hook, id::SET_PED_AS_GROUP_LEADER, &[la, lb, ga, gb, 0]);
        call(hook, id::SET_PED_AS_GROUP_MEMBER, &[ma, mb, ga, gb]);
        call(hook, id::SET_PED_CAN_TELEPORT_TO_GROUP_LEADER, &[ma, mb, ga, gb, 0]);
    }
    Some(group)
}

/// Whether `ped` is a member of `group`.
unsafe fn in_group(hook: &Hook, ped: Entity, group: Entity) -> bool {
    let [a, b] = ped.cells();
    let [ga, gb] = group.cells();
    unsafe { cell(hook, id::IS_PED_GROUP_MEMBER, &[a, b, ga, gb, 0]) & 0xFF != 0 }
}

/// How long a double has stood short of its standing peer's spot before it is
/// put on it (`gait=12`).
const STAND_SETTLE: Duration = Duration::from_secs(1);
/// How far a pushed double (`gait=13`) may face away from its way before it is
/// turned: a turn every frame would be a placement every frame.
const HEADING_SLACK: f32 = 0.25;

/// Pushes a double on its own legs towards its spot (`gait=12`, `13`) the way
/// the Run Speed trick pushes the player: a force
/// of type 1 in the ped's own frame, only while it is on foot and on the
/// ground (in the air a push adds up frame after frame: a trainer saw one fling
/// the player 230 m), and not while it falls, jumps, climbs, vaults or lies in
/// a ragdoll; with `legs`, only while the engine says it walks, runs or
/// sprints, so that a double with no legs is not slid along.  Returns the
/// extra velocity it was given.
unsafe fn push_double(
    hook: &Hook,
    ped: Entity,
    goal: [f32; 3],
    legs: bool,
    way: Option<[f32; 3]>,
    most: f32,
) -> Option<[f32; 2]> {
    let [a, b] = ped.cells();
    let yes = |native: u64| (unsafe { cell(hook, native, &[a, b]) }) & 0xFF != 0;
    if legs && !(yes(id::IS_PED_WALKING) || yes(id::IS_PED_RUNNING) || yes(id::IS_PED_SPRINTING)) {
        return None;
    }
    if !yes(id::IS_PED_ON_FOOT)
        || yes(id::IS_ENTITY_IN_AIR)
        || yes(id::IS_PED_FALLING)
        || yes(id::IS_PED_JUMPING)
        || yes(id::IS_PED_RAGDOLL)
        || yes(id::IS_PED_CLIMBING)
        || yes(id::IS_PED_VAULTING)
    {
        return None;
    }
    let here = unsafe { coords(hook, ped) };
    let h = unsafe { heading(hook, ped) };
    // With the velocity of its spot given, a double not yet up to that speed
    // (a forced gait takes a moment to set off) is pushed up to it as well.
    let (force, dv) = match way {
        Some(v) => {
            let speed = f32::from_bits(unsafe { cell(hook, id::GET_ENTITY_SPEED, &[a, b]) } as u32);
            legs::push_with(here, goal, h, legs::feed(v, speed), most)?
        }
        None => legs::push_with(here, goal, h, [0.0; 2], most)?,
    };
    let [xy, z] = pack([force[0], force[1], 0.0]);
    // The call: type 1, no offset, bone 0, direction and force in the
    // ped's own frame, the up vector ignored.
    unsafe { call(hook, id::APPLY_FORCE_TO_ENTITY, &[a, b, 1, xy, z, 0, 0, 0, 1, 1, 1, 0, 1]) };
    Some(dv)
}

/// What one frame asks of a guided double: the way (`gait`), the peer's pace
/// (`None` while it stands), where the double is drawn and which way it
/// faces, the velocity of the path it is drawn on, the push its spot implies
/// this frame (none when the spot held still), and whether that spot moved or
/// the double must be put on it anyway.
#[derive(Debug, Clone, Copy)]
struct Order {
    mode: u8,
    going: Option<Pace>,
    goal: [f32; 3],
    goal_h: f32,
    velocity: [f32; 3],
    push: [f32; 3],
    moved: bool,
    settle: bool,
}

/// One frame of a double walked after a hidden guide (`gait=8`, `9`, `10`):
/// the guide is made when there is none and put ahead of the double, and the
/// double is ordered after it (`8`, `9`) or is in its group (`10`), then held
/// on its path (`8`) or put back when it strays (`9`, `10`).
#[allow(clippy::too_many_arguments)]
unsafe fn guided_frame(
    hook: &Hook,
    spawner: &mut create::Spawner,
    stream: &mut Stream,
    puppet: &mut Puppet,
    name: &str,
    order: Order,
    note: bool,
    now: Instant,
) {
    let Order { mode, going, goal, goal_h, velocity, push, moved, settle } = order;
    let say = |line: &str| if note { legs_note(hook, line) } else { log_line(hook, line) };
    if puppet.guide.is_none() && now >= puppet.guide_retry {
        let key = model::key_of(GUIDE_MODEL).unwrap_or(0);
        if unsafe { stream.ready(hook, key, now) } {
            puppet.guide_retry = now + Duration::from_secs(3);
            match spawner.ped(hook, key, goal, goal_h) {
                Ok(ped) => {
                    unsafe { hide_guide(hook, ped) };
                    let group = if mode == 10 { unsafe { make_group(hook, ped, puppet.entity) } } else { None };
                    say(&match (mode, group) {
                        (10, Some(group)) => format!(
                            "guide for {name}: made and hidden; its group 0x{:X}:{:X} has the double in it: {}",
                            group.a,
                            group.b,
                            u8::from(unsafe { in_group(hook, puppet.entity, group) })
                        ),
                        (10, None) => format!("guide for {name}: made and hidden, but the game gave no group to put the double in"),
                        _ => format!("guide for {name}: made and hidden (frozen, no collision)"),
                    });
                    puppet.guide = Some(Guide {
                        ped,
                        group,
                        put: goal,
                        pace: None,
                        at: now,
                        check: now,
                        moving: None,
                        leads: if matches!(mode, 15 | 16) { legs::LEAD_START_ONE } else { legs::LEAD_START },
                        last: None,
                        still: None,
                        steady: None,
                        started: None,
                    });
                }
                Err(why) => say(&format!("no guide for {name}: {why}")),
            }
        }
    }
    let Some(guide) = puppet.guide.as_mut() else {
        // Until there is a guide the double is carried, as with no legs.
        if settle || moved {
            unsafe {
                carry(hook, puppet.entity, goal, push);
                set_heading(hook, puppet.entity, goal_h);
            }
        }
        puppet.p = goal;
        puppet.h = goal_h;
        return;
    };
    // Aimed along the path, not this frame's push: a frame on which the drawn
    // spot holds still between two packets must not pull the guide back onto
    // the double, or the double arrives and stops mid-stride.
    let spot = match going {
        Some(pace) if matches!(mode, 12 | 14..=16) => {
            legs::guide_spot_at(goal, velocity, true, guide.leads[legs::pace_index(pace)])
        }
        _ => legs::guide_spot(goal, velocity, going.is_some()),
    };
    if settle || flat(spot, guide.put) > 0.02 || (spot[2] - guide.put[2]).abs() > 0.05 {
        unsafe { put_guide(hook, guide.ped, spot, goal_h) };
        guide.put = spot;
    }
    // The follow order: given when the peer first moves, and again when its
    // pace changes.  It is never taken back while the way lasts: a peer who
    // stops has its guide on its spot, and the double stops beside it.  Every
    // few seconds of walking the engine is asked whether the double still
    // walks; one that shows nothing at all has had its order dropped.
    let mut again = false;
    guide.moving = if going.is_some() { Some(guide.moving.unwrap_or(now)) } else { None };
    if mode != 10
        && guide.pace.is_some()
        && guide.moving.is_some_and(|since| {
            // On one order the double is a second or two getting into a run.
            now >= since + if matches!(mode, 15 | 16) { GUIDE_SET_OFF * 3 } else { GUIDE_SET_OFF }
        })
        && now >= guide.at + GUIDE_CHECK
        && now >= guide.check
    {
        guide.check = now + GUIDE_CHECK;
        let (speed, mbr, walk, run, sprint) = unsafe { gait_now(hook, puppet.entity) };
        // Not the speed: a double held on its path is pushed along it, and
        // reads as moving whether or not its legs do.
        again = !(walk || run || sprint) && mbr < 0.1;
        if again {
            say(&format!("order to {name} gait={mode} again: the engine reports no walk ({speed:.2} m/s, move blend {mbr:.2})"));
        }
    }
    // `14`: a peer setting off is seen walking, then running, then sprinting
    // within half a second, and an order for each would start the double
    // three times over; its pace is waited on until it has held a moment.
    let steady = match (mode, going) {
        (14, Some(pace)) => {
            let since = match guide.steady {
                Some((seen, since)) if seen == pace => since,
                _ => now,
            };
            guide.steady = Some((pace, since));
            again || now >= since + Duration::from_secs_f32(legs::STEADY)
        }
        (14, None) => {
            guide.steady = None;
            true
        }
        _ => true,
    };
    if mode != 10
        && steady
        && let Some(pace) = going
        // `15`: one order for good, at a sprint; how far ahead its guide goes
        // sets the double's gait, and no change of pace starts it again.
        && (again || if matches!(mode, 15 | 16) { guide.pace.is_none() } else { guide.pace != Some(pace) })
        && now >= guide.at + STRIDE_PAUSE
    {
        unsafe {
            if guide.pace.is_none() {
                keep_task(hook, puppet.entity);
            }
            task_follow(
                hook,
                puppet.entity,
                guide.ped,
                [0.0; 3],
                if matches!(mode, 15 | 16) { Pace::Sprint.blend() } else { pace.blend() },
            );
        }
        if note {
            let (script, plain) = unsafe { status_of(hook, puppet.entity, status_names(mode)) };
            legs_note(
                hook,
                &format!("order to {name} gait={mode} {pace:?} (follow its guide): status {script}/{plain} at once"),
            );
        }
        guide.pace = Some(pace);
        guide.at = now;
    }
    // A double in a group follows its leader with no order; one whose group
    // the game would not make is carried, as with no legs.
    let following = guide.group.is_some() || guide.pace.is_some();
    unsafe {
        if !following {
            // Not ordered yet (the peer has not moved): carried, as with no legs.
            if settle || moved {
                carry(hook, puppet.entity, goal, push);
                set_heading(hook, puppet.entity, goal_h);
            }
        } else if mode == 8 {
            // Held on its path every frame, its order kept: the order plays
            // the gait, the placement keeps the spot.
            carry_walking(hook, puppet.entity, goal, push);
            set_heading(hook, puppet.entity, goal_h);
        } else if matches!(mode, 12 | 14..=16) {
            // On its own legs and never put on its spot while it walks (that
            // stops them): pushed towards it instead, and its guide's lead
            // grows while it keeps needing a push forwards.
            let dt = guide.last.map_or(0.0, |last| now.saturating_duration_since(last).as_secs_f32());
            guide.last = Some(now);
            let here = coords(hook, puppet.entity);
            let off = apart(here, goal);
            puppet.pushed = None;
            let (far, stand_gap) = if matches!(mode, 14..=16) {
                (legs::PUSH_FAR_LOOSE, legs::STAND_GAP_LOOSE)
            } else {
                (legs::PUSH_FAR, legs::STAND_GAP)
            };
            if going.is_none() || going == Some(Pace::Walk) {
                guide.started = None;
            }
            if settle || off > far {
                carry_walking(hook, puppet.entity, goal, push);
                set_heading(hook, puppet.entity, goal_h);
                guide.still = None;
            } else if let Some(pace) = going {
                guide.still = None;
                // `14`: pushed only once its legs have brought it most of
                // the way up to its peer's speed, and never by more than a
                // share of its own speed: a harder push is a slide.
                let own = f32::from_bits(cell(hook, id::GET_ENTITY_SPEED, &puppet.entity.cells()) as u32);
                let pace_of_spot = (velocity[0] * velocity[0] + velocity[1] * velocity[1]).sqrt();
                if matches!(mode, 14..=16) {
                    // `16`: put into its run or sprint once as it sets off,
                    // where the order alone takes a second or two; its legs
                    // carry it from there, and nothing pushes it.
                    if mode == 16
                        && pace != Pace::Walk
                        && guide.started != Some(pace)
                        && guide.pace.is_some()
                    {
                        if own < legs::GENTLE_FROM * pace_of_spot {
                            force_motion(hook, puppet.entity, motion_of(pace));
                        }
                        guide.started = Some(pace);
                    }
                    if let Some(most) = legs::gentle(own, pace_of_spot) {
                        puppet.pushed = push_double(hook, puppet.entity, goal, true, None, most);
                    }
                    if let Some(dv) = puppet.pushed {
                        let i = legs::pace_index(pace);
                        guide.leads[i] = legs::lead_step(guide.leads[i], dv, velocity, dt);
                    }
                } else if let Some(dv) = push_double(hook, puppet.entity, goal, true, None, legs::PUSH_MAX) {
                    let i = legs::pace_index(pace);
                    guide.leads[i] = legs::lead_step(guide.leads[i], dv, velocity, dt);
                    puppet.pushed = Some(dv);
                }
            } else {
                // The peer stands, and its guide stands on its spot: the
                // double walks there and stops.  One that has stopped short
                // of it is put on it (nothing moves to be stopped).
                let speed = f32::from_bits(cell(hook, id::GET_ENTITY_SPEED, &puppet.entity.cells()) as u32);
                if off > stand_gap && speed < 0.2 {
                    let since = *guide.still.get_or_insert(now);
                    if now.duration_since(since) >= STAND_SETTLE {
                        carry(hook, puppet.entity, goal, [0.0; 3]);
                        set_heading(hook, puppet.entity, goal_h);
                        guide.still = None;
                    }
                } else {
                    guide.still = None;
                }
            }
        } else if settle || apart(coords(hook, puppet.entity), goal) > legs::GUIDE_GAP {
            carry_walking(hook, puppet.entity, goal, push);
            set_heading(hook, puppet.entity, goal_h);
        }
    }
    puppet.p = goal;
    puppet.h = goal_h;
}

/// The measurement, in the legs test's log once a second while a peer moves:
/// `walk=1` (or `run=1`, `sprint=1`) is a double on its own legs, `walk=0
/// run=0 sprint=0` one that is only carried; `off` is how far the ped is from
/// where it is drawn, and a guided double says how far it is from its guide.
#[allow(clippy::too_many_arguments)]
unsafe fn gait_note(
    hook: &Hook,
    puppet: &mut Puppet,
    name: &str,
    asked: u8,
    mode: u8,
    going: Option<Pace>,
    goal: [f32; 3],
    cfg: &Config,
    now: Instant,
) {
    if cfg.legs_test == 0 || now < puppet.note_at {
        return;
    }
    let Some(pace) = going else { return };
    puppet.note_at = now + Duration::from_secs(1);
    let here = unsafe { coords(hook, puppet.entity) };
    let report = unsafe { gait_report(hook, puppet.entity, status_names(mode)) };
    let guide = match &puppet.guide {
        _ if !legs::guided(mode) => String::new(),
        None => ", no guide yet".to_string(),
        Some(guide) => match guide.group {
            Some(group) => format!(
                ", {:.1} m from its guide, in its group: {}",
                flat(here, guide.put),
                u8::from(unsafe { in_group(hook, puppet.entity, group) })
            ),
            None => format!(", {:.1} m from its guide", flat(here, guide.put)),
        },
    };
    // A pushed double says its guide's lead at this pace and its push.
    let lead = match &puppet.guide {
        Some(guide) if matches!(mode, 12 | 14..=16) => format!(", lead {:.1} m", guide.leads[legs::pace_index(pace)]),
        _ => String::new(),
    };
    let pushed = match puppet.pushed {
        _ if !legs::pushed(mode) => String::new(),
        Some(dv) => format!(", pushed {:.2} m/s", (dv[0] * dv[0] + dv[1] * dv[1]).sqrt()),
        None => ", not pushed".to_string(),
    };
    // The automatic way says which way it has the double on: `11>8`.
    let gait = if asked == legs::AUTO { format!("{asked}>{mode}") } else { mode.to_string() };
    legs_note(
        hook,
        &format!(
            "double {name} gait={gait} {pace:?} peer {:.2} m/s, {:.2} m off{guide}{lead}{pushed}: {report}",
            puppet.pacer.speed(),
            apart(here, goal)
        ),
    );
}

/// How often a peer is looked at for being off the ground, and how often the
/// local player's ground is read while that reading is being checked.
const ALOFT_EVERY: Duration = Duration::from_millis(100);
const GAUGE_EVERY: Duration = Duration::from_millis(500);
/// How many times in how long the log is told that one peer left the ground
/// or landed: a flight is two lines, a peer hopping from roof to roof for
/// minutes is not a line for every hop.
const ALOFT_LINES: u8 = 6;
const ALOFT_WINDOW: Duration = Duration::from_secs(10);

/// The watch on whether a double's peer, last heard at `at`, is on the ground
/// (see `legs::Aloft`): whether it is off it, and whether it landed on this
/// frame.  A peer that leaves the ground takes its double off its legs: the
/// order the double was on goes, and what its way kept of that order, so the
/// way starts afresh when the peer lands.
#[allow(clippy::too_many_arguments)]
unsafe fn aloft_frame(
    hook: &Hook,
    puppet: &mut Puppet,
    name: &str,
    at: [f32; 3],
    mode: u8,
    going: Option<Pace>,
    checked: bool,
    now: Instant,
) -> (bool, bool) {
    if now < puppet.aloft_at {
        return (puppet.aloft.up(), false);
    }
    puppet.aloft_at = now + ALOFT_EVERY;
    let gap = unsafe { over_ground(hook, at, checked) };
    // A peer whose packets no longer move it stands, however fast it went.
    let speed = if going.is_some() { puppet.pacer.speed() } else { 0.0 };
    let Some(up) = puppet.aloft.look(gap, speed, at[2], now) else {
        return (puppet.aloft.up(), false);
    };
    if up {
        unsafe {
            clear_tasks(hook, puppet.entity);
            if matches!(mode, 2 | 3 | 13 | 16) {
                force_motion(hook, puppet.entity, id::MOTION_IDLE);
            }
        }
        puppet.stride = None;
        puppet.pushed = None;
        if let Some(guide) = puppet.guide.as_mut() {
            guide.pace = None;
            guide.moving = None;
            guide.steady = None;
            guide.started = None;
            guide.still = None;
            guide.last = None;
        }
    }
    if now >= puppet.aloft_said + ALOFT_WINDOW {
        puppet.aloft_said = now;
        puppet.aloft_lines = 0;
    }
    if puppet.aloft_lines < ALOFT_LINES {
        let reading = match gap {
            Some(gap) if gap.is_finite() => format!("{gap:.1} m over the ground"),
            Some(_) => "no floor under it".to_string(),
            None => "no ground known under it".to_string(),
        };
        let unsaid = match puppet.aloft_unsaid {
            0 => String::new(),
            n => format!(" ({n} changes were not said)"),
        };
        log_line(
            hook,
            &if up {
                format!("{name} is off the ground ({reading}, {speed:.1} m/s): its double is placed where it is{unsaid}")
            } else {
                format!("{name} is back on the ground ({reading}, {speed:.1} m/s): its double is on its legs again{unsaid}")
            },
        );
        puppet.aloft_lines += 1;
        puppet.aloft_unsaid = 0;
    } else {
        puppet.aloft_unsaid += 1;
    }
    (up, !up)
}

/// The rung of the automatic way's ladder the last double had to go down
/// to: where a new double starts, since a way this game refused once it
/// refuses again.
static AUTO_RUNG: AtomicUsize = AtomicUsize::new(0);

/// The automatic way's watch over one double (`gait=11`): whether the way it
/// is on shows a walk while its peer moves, and the next way down when it
/// does not (see `legs::Auto`).
unsafe fn auto_frame(hook: &Hook, puppet: &mut Puppet, name: &str, mode: u8, going: Option<Pace>, note: bool, now: Instant) {
    if puppet.auto.settled() {
        return;
    }
    // A double in the air or off its feet shows no walk whatever it was
    // ordered, which says nothing about the way it is on.
    let [a, b] = puppet.entity.cells();
    let afoot = unsafe { cell(hook, id::IS_PED_ON_FOOT, &[a, b]) } & 0xFF != 0
        && unsafe { cell(hook, id::IS_ENTITY_IN_AIR, &[a, b]) } & 0xFF == 0;
    if !afoot {
        puppet.auto.pause(now);
        return;
    }
    let ordered = if legs::guided(mode) {
        puppet.guide.as_ref().is_some_and(|guide| guide.group.is_some() || guide.pace.is_some())
    } else {
        puppet.stride.is_some()
    };
    // What the engine reports is read only while it can decide something.
    let legs_now = ordered && going.is_some() && {
        let (_, mbr, walk, run, sprint) = unsafe { gait_now(hook, puppet.entity) };
        walk || run || sprint || mbr >= 0.5
    };
    let say = |line: &str| if note { legs_note(hook, line) } else { log_line(hook, line) };
    match puppet.auto.judge(ordered, going.is_some(), legs_now, now) {
        legs::Turn::Wait => {}
        legs::Turn::Keep(kept) => say(&format!(
            "automatic: gait={kept} gives {name} legs here, and is kept ({})",
            legs::way_name(kept)
        )),
        legs::Turn::Next { from, to } => {
            AUTO_RUNG.fetch_max(puppet.auto.rung(), Ordering::Relaxed);
            say(&format!(
                "automatic: gait={from} gave {name} no legs in {:.1} s of walking; now gait={to} ({})",
                legs::JUDGE,
                legs::way_name(to)
            ));
        }
    }
}

/// Takes a double's guide away, and the group they were in.
unsafe fn drop_guide(hook: &Hook, double: Entity, guide: Option<Guide>) {
    let Some(guide) = guide else { return };
    unsafe {
        if let Some(group) = guide.group {
            if double.valid() {
                call(hook, id::REMOVE_PED_FROM_GROUP, &double.cells());
            }
            call(hook, id::REMOVE_GROUP, &group.cells());
        }
        delete(hook, guide.ped);
    }
}

unsafe fn set_heading(hook: &Hook, e: Entity, h: f32) {
    let [a, b] = e.cells();
    unsafe { call(hook, id::SET_ENTITY_HEADING, &[a, b, h.to_bits() as u64]) };
}

unsafe fn show_ped(hook: &Hook, e: Entity) {
    let [a, b] = e.cells();
    unsafe {
        // The game's own async create leaves a new ped invisible, and a
        // mission entity is not cleared away by the world's cleanup.
        call(hook, id::SET_ENTITY_AS_MISSION_ENTITY, &[a, b, 1, 1]);
        call(hook, id::SET_ENTITY_VISIBLE, &[a, b, 1]);
        call(hook, id::SET_ENTITY_INVINCIBLE, &[a, b, 1]);
    }
}

/// A ped that walks and a car that drives need the world to hold them: a
/// mission entity with no collision walks through the pavement, and one that
/// nothing is allowed to interrupt stands in the road instead of getting out
/// of a car's way.
unsafe fn give_body(hook: &Hook, e: Entity) {
    let [a, b] = e.cells();
    unsafe {
        call(hook, id::SET_ENTITY_COLLISION, &[a, b, 1, 1, 1]);
        call(hook, id::SET_BLOCKING_OF_NON_TEMPORARY_EVENTS, &[a, b, 1]);
    }
}

/// Lets a replicated ped play the game's own idle and walk animations on top
/// of the task it is given, so it does not stand there like a mannequin.
unsafe fn give_gait(hook: &Hook, ped: Entity) {
    let [a, b] = ped.cells();
    unsafe { call(hook, id::SET_PED_CAN_PLAY_AMBIENT_ANIMS, &[a, b, 1]) };
}

/// Whether `ped` is riding in something.  The host's car carries its own
/// driver, so its passengers must not also be drawn standing in the road.
unsafe fn riding(hook: &Hook, e: Entity) -> bool {
    let [a, b] = e.cells();
    // The native takes three flags after the ped; passing two left the third
    // reading whatever the previous call had pushed.
    unsafe { cell(hook, id::IS_PED_IN_ANY_VEHICLE, &[a, b, 0, 0, 0]) & 0xFF != 0 }
}

/// Puts `ped` in `seat` of `car`; `-1` is the driver's.
unsafe fn sit_in(hook: &Hook, ped: Entity, car: Entity, seat: i32) {
    let [a, b] = ped.cells();
    let [v, w] = car.cells();
    unsafe { call(hook, id::SET_PED_INTO_VEHICLE, &[a, b, v, w, seat as u64]) };
}

/// The car `ped` is sitting in, if it is sitting in one.
unsafe fn vehicle_in(hook: &Hook, ped: Entity) -> Option<Entity> {
    if !unsafe { riding(hook, ped) } {
        return None;
    }
    let [a, b] = ped.cells();
    let car = unsafe { entity_of(hook, id::GET_VEHICLE_PED_IS_USING, &[a, b, 0]) };
    (car.valid() && car != ped).then_some(car)
}

/// The car this player is sitting in, as it goes on the wire.
unsafe fn ride_of(hook: &Hook, ped: Entity) -> Option<Ride> {
    let car = unsafe { vehicle_in(hook, ped) }?;
    let m = unsafe { cell(hook, id::GET_ENTITY_MODEL, &car.cells()) };
    if m == 0 {
        return None;
    }
    let mp = unsafe { max_passengers(hook, car) };
    let seat = unsafe { seat_of(hook, ped) };
    let p = unsafe { coords(hook, car) };
    let h = unsafe { heading(hook, car) };
    let rot = unsafe { entity_rot(hook, car) };
    let sr = unsafe { siren_on(hook, car) };
    let eh = unsafe { engine_health(hook, car) }.clamp(-100.0, 1000.0) as i16;
    let ty = unsafe { tyre_burst_mask(hook, car) };
    let dr = unsafe { door_open_mask(hook, car) };
    let db = unsafe { door_broken_mask(hook, car) };
    let rs = unsafe { read_radio(hook) };
    Some(Ride { m, p, h, st: seat, mp, rd: false, rot, sr, eh, ty: 0, dr: 0, db: 0, rs: 0 }.with_details(ty, dr, db, rs))
}

/// Turns a replicated car's engine over, so it idles, revs and sounds like the
/// car it is instead of a parked shape.
unsafe fn start_engine(hook: &Hook, car: Entity) {
    let [v, w] = car.cells();
    unsafe { call(hook, id::SET_VEHICLE_ENGINE_ON, &[v, w, 1, 1, 0]) };
}

/// `TASK_GO_STRAIGHT_TO_COORD`: the ped walks to the packet's position on its
/// own legs, so its locomotion plays.  The speed is a move-blend ratio, not
/// metres per second: 1 is a walk, 2 a jog, 3 a run.
unsafe fn task_walk(hook: &Hook, ped: Entity, to: [f32; 3], speed: f32) {
    let [a, b] = ped.cells();
    let blend = (speed / 1.4).clamp(0.5, 3.0);
    unsafe {
        call(
            hook,
            id::TASK_GO_STRAIGHT_TO_COORD,
            &[
                a,
                b,
                u64::from(to[0].to_bits()),
                u64::from(to[1].to_bits()),
                u64::from(to[2].to_bits()),
                u64::from(blend.to_bits()),
                3_000, // how long the walk may take, in game time
                0,
                0,
                u64::from(0.5f32.to_bits()),
                u64::from(0.5f32.to_bits()),
                0,
            ],
        );
    }
}

/// What the game's own traffic drives like (`786603`: normal, no shortcuts
/// through walls, obeying the road).
const DRIVING_STYLE: u64 = 786_603;

/// `TASK_VEHICLE_DRIVE_TO_COORD`: the seated driver drives the car to the
/// packet's position, so the wheels, the engine and the suspension are the
/// game's rather than a shape sliding over the tarmac.
unsafe fn task_drive(hook: &Hook, driver: Entity, car: Entity, to: [f32; 3], speed: f32) {
    let [a, b] = driver.cells();
    let [v, w] = car.cells();
    let xy = (to[0].to_bits() as u64) | ((to[1].to_bits() as u64) << 32);
    let zw = u64::from(to[2].to_bits());
    unsafe {
        call(
            hook,
            id::TASK_VEHICLE_DRIVE_TO_COORD,
            &[
                a,
                b,
                v,
                w,
                xy,
                zw,
                u64::from(speed.clamp(1.0, 30.0).to_bits()),
                0,
                0, // this vehicle's own model
                DRIVING_STYLE,
                u64::from(3.0f32.to_bits()), // how close it stops
                u64::from(0.0f32.to_bits()), // no straight-line shortcut
            ],
        );
    }
}

/// Deletes any entity: a ped, a vehicle, what this mod made.
unsafe fn delete(hook: &Hook, e: Entity) {
    if !e.valid() {
        return;
    }
    let mut reference = e;
    unsafe {
        call(hook, id::DELETE_ENTITY, &[&mut reference as *mut Entity as u64]);
    }
}

// ---- Reading the world around us -------------------------------------------
//
// `GET_PED_NEARBY_PEDS` / `_VEHICLES` do not fill the buffer they are given:
// they write a pointer to the game's own managed array in its first cell.
// That layout was read in game on 2026-12-02 — element count at qword 2,
// then 16-byte entity references from qword 5 — and every reference is checked
// with `DOES_ENTITY_EXIST` before it is used.
unsafe fn scan_managed(hook: &Hook, native: u64, who: Entity, third: Option<u64>) -> Option<Vec<Entity>> {
    /// The game writes this buffer 16 bytes at a time.
    #[repr(align(16))]
    struct Aligned([u64; 8]);
    let mut buf = Aligned([0u64; 8]);
    let at = buf.0.as_mut_ptr() as u64;
    let [a, b] = who.cells();
    let mut cells = vec![a, b, at];
    if let Some(arg) = third {
        cells.push(arg);
    }
    unsafe { call(hook, native, &cells) };
    let array = buf.0[0];
    if array == 0 || !unsafe { readable(array, 0x30) } {
        return None;
    }
    let count = unsafe { rd64(array + 16) };
    if count > 512 {
        return None;
    }
    if count == 0 {
        return Some(Vec::new());
    }
    if !unsafe { readable(array + 0x28, count as usize * 16) } {
        return None;
    }
    let mut out = Vec::new();
    for i in 0..count {
        let a = unsafe { rd64(array + 0x28 + i * 16) };
        let b = unsafe { rd64(array + 0x28 + i * 16 + 8) };
        let e = Entity { a, b };
        if e.valid() {
            out.push(e);
        }
    }
    Some(out)
}

/// The nearest peds the game knows around `at`, sampled on a ring: what the
/// scan falls back to when the managed list cannot be read at all.  An empty
/// list is an answer; a list that is not there is not, which is the difference
/// this exists for.
unsafe fn closest_peds(hook: &Hook, at: [f32; 3], radius: f32, out: &mut Vec<Entity>) {
    let r = radius * 0.6;
    for i in -1..8 {
        let mut p = at;
        if i >= 0 {
            let a = i as f32 * 0.785_398_2;
            p[0] += r * a.cos();
            p[1] += r * a.sin();
        }
        let [xy, z] = pack(p);
        let mut found = [0u64; 2];
        let ok = unsafe {
            cell(
                hook,
                id::GET_CLOSEST_PED,
                &[
                    xy,
                    z,
                    u64::from((radius * 0.5).to_bits()),
                    1,
                    1,
                    found.as_mut_ptr() as u64,
                    0,
                    0,
                    0,
                    0,
                ],
            )
        };
        let e = Entity { a: found[0], b: found[1] };
        if ok & 0xFF != 0 && e.valid() && !out.contains(&e) {
            out.push(e);
        }
    }
}

/// The nearest vehicles around `at`, the same way.
unsafe fn closest_vehicles(hook: &Hook, at: [f32; 3], radius: f32, out: &mut Vec<Entity>) {
    let r = radius * 0.6;
    for i in -1..8 {
        let mut p = at;
        if i >= 0 {
            let a = i as f32 * 0.785_398_2;
            p[0] += r * a.cos();
            p[1] += r * a.sin();
        }
        let [xy, z] = pack(p);
        // 70: the flags ViceMenu passes, the only ones checked in game.
        let car = unsafe {
            entity_of(
                hook,
                id::GET_CLOSEST_VEHICLE,
                &[xy, z, u64::from((radius * 0.5).to_bits()), 0, 70],
            )
        };
        if car.valid() && !out.contains(&car) {
            out.push(car);
        }
    }
}

/// What one entity is, as it goes on the wire: its model, where it is, what it
/// has in its hands and how much health it has left.  A vehicle has neither of
/// the last two.
unsafe fn seen_of(hook: &Hook, e: Entity, host_ped: Entity) -> entities::Seen {
    let cells = e.cells();
    let model = unsafe { cell(hook, id::GET_ENTITY_MODEL, &cells) };
    let vehicle = unsafe { cell(hook, id::IS_ENTITY_A_VEHICLE, &cells) } & 0xFF != 0;
    let is_mission = (unsafe { cell(hook, id::IS_ENTITY_A_MISSION_ENTITY, &cells) } & 0xFF != 0)
        || (unsafe { cell(hook, id::GET_ENTITY_POPULATION_TYPE, &cells) } as u32 == 7);
    let mut fl = 0u8;
    if unsafe { on_fire(hook, e) } {
        fl |= entities::FL_ON_FIRE;
    }
    let (w, hp, hd, eh, rot, dm, ty, dr, db) = if vehicle {
        let eng = unsafe { engine_health(hook, e) };
        if eng <= 0.0 || (unsafe { has_native(hook, id::IS_ENTITY_DEAD) }
            && unsafe { cell(hook, id::IS_ENTITY_DEAD, &cells) } & 0xFF != 0)
        {
            fl |= entities::FL_DEAD;
        }
        if unsafe { siren_on(hook, e) } {
            fl |= entities::FL_SIREN;
        }
        let mut driver_model = 0u64;
        if unsafe { has_native(hook, id::GET_DRIVER_OF_VEHICLE) } {
            let driver = unsafe { entity_of(hook, id::GET_DRIVER_OF_VEHICLE, &cells) };
            if driver.valid() && unsafe { exists(hook, driver) } {
                fl |= entities::FL_HAS_DRIVER;
                driver_model = unsafe { cell(hook, id::GET_ENTITY_MODEL, &driver.cells()) };
            }
        }
        let r = unsafe { entity_rot(hook, e) };
        let ty = unsafe { tyre_burst_mask(hook, e) };
        let dr = unsafe { door_open_mask(hook, e) };
        let db = unsafe { door_broken_mask(hook, e) };
        (0, 0, entities::DISP_NEUTRAL, eng.clamp(-100.0, 1000.0) as i16, r, driver_model, ty, dr, db)
    } else {
        if unsafe { is_dead(hook, e) } {
            fl |= entities::FL_DEAD;
        }
        if unsafe { cell(hook, id::IS_PED_SHOOTING, &cells) } & 0xFF != 0 {
            fl |= entities::FL_SHOOTING;
        }
        if unsafe { cell(hook, id::IS_PED_RAGDOLL, &cells) } & 0xFF != 0 {
            fl |= entities::FL_RAGDOLL;
        }
        let w = unsafe { weapon_of(hook, e) };
        let hp = unsafe { health(hook, e) };
        let in_combat = unsafe { cell(hook, id::IS_PED_IN_COMBAT, &[cells[0], cells[1], 0, 0]) } & 0xFF != 0;
        let hd = if host_ped.valid() && unsafe { has_native(hook, id::GET_RELATIONSHIP_BETWEEN_PEDS) } {
            let [ha, hb] = host_ped.cells();
            let rel = unsafe { cell(hook, id::GET_RELATIONSHIP_BETWEEN_PEDS, &[cells[0], cells[1], ha, hb]) } as u32;
            match rel {
                4 | 5 => entities::DISP_HOSTILE,
                0 | 1 | 2 => entities::DISP_FRIENDLY,
                _ if in_combat || (is_mission && w != 0) => entities::DISP_HOSTILE,
                _ => entities::DISP_NEUTRAL,
            }
        } else if in_combat || (is_mission && w != 0) {
            entities::DISP_HOSTILE
        } else {
            entities::DISP_NEUTRAL
        };
        (w, hp, hd, 0, [0.0; 3], 0, 0, 0, 0)
    };
    entities::Seen {
        m: model,
        p: unsafe { coords(hook, e) },
        h: unsafe { heading(hook, e) },
        k: if vehicle { entities::VEHICLE } else { entities::PED },
        w,
        hp,
        ms: is_mission,
        hd,
        fl,
        eh,
        rot,
        dm,
        ty,
        dr,
        db,
    }
}

/// The peds and vehicles around `ped`, nearest first (mission entities always
/// first in Story Co-op mode), within `cfg.ent_radius`.
/// Other players' peds are left out: they are drawn as their own puppets, and
/// so is the car the local player is in -- it is not the world's to hand out.
unsafe fn nearby(hook: &Hook, ped: Entity, cfg: &Config, skip: &[Entity]) -> Vec<entities::Seen> {
    let mut out: Vec<entities::Seen> = Vec::new();
    let here = unsafe { coords(hook, ped) };
    let own = unsafe { vehicle_in(hook, ped) };
    let radius = cfg.ent_radius.clamp(20.0, 300.0);
    let mission_radius = if cfg.story_coop { radius.max(180.0) } else { radius };
    let max_count = if cfg.story_coop {
        cfg.story_ent_max.clamp(4, MAX_STORY_REMOTE)
    } else {
        cfg.ent_max.clamp(1, MAX_REMOTE)
    };
    let mut found: Vec<Entity> = Vec::new();
    for (native, third) in [
        (id::GET_PED_NEARBY_PEDS, Some((-1i64) as u64)),
        (id::GET_PED_NEARBY_VEHICLES, None),
    ] {
        match unsafe { scan_managed(hook, native, ped, third) } {
            Some(list) => found.extend(list),
            None if native == id::GET_PED_NEARBY_PEDS => {
                unsafe { closest_peds(hook, here, radius, &mut found) }
            }
            None => unsafe { closest_vehicles(hook, here, radius, &mut found) },
        }
    }
    if cfg.story_coop && hook.world_get_all.is_some() {
        for kind in [VH_WORLD_PEDS, VH_WORLD_VEHICLES] {
            found.extend(unsafe { world_entities(hook, kind, 256) });
        }
    }
    let mut taken: Vec<Entity> = Vec::new();
    for e in found {
        if e == ped || Some(e) == own || taken.contains(&e) || !unsafe { exists(hook, e) } {
            continue;
        }
        // What this mod made for the other players is not this world's:
        // sending a puppet back would draw a second copy of it over there.
        if skip.contains(&e) {
            continue;
        }
        let a_ped = unsafe { cell(hook, id::IS_ENTITY_A_PED, &e.cells()) } & 0xFF != 0;
        let a_vehicle = unsafe { cell(hook, id::IS_ENTITY_A_VEHICLE, &e.cells()) } & 0xFF != 0;
        if !a_ped && !a_vehicle {
            continue;
        }
        if a_ped && unsafe { cell(hook, id::IS_PED_A_PLAYER, &e.cells()) } & 0xFF != 0 {
            continue;
        }
        // A ped the host's world is driving is drawn by the car around it,
        // not on its own: the car brings its own driver with it.
        if a_ped && unsafe { riding(hook, e) } {
            continue;
        }
        let seen = unsafe { seen_of(hook, e, ped) };
        let limit = if seen.ms { mission_radius } else { radius };
        if seen.m == 0 || apart(here, seen.p) > limit {
            continue;
        }
        taken.push(e);
        out.push(seen);
    }
    if cfg.story_coop && cfg.story_sync_props && hook.world_get_all.is_some() {
        for e in unsafe { world_entities(hook, VH_WORLD_OBJECTS, 128) } {
            if taken.contains(&e) || skip.contains(&e) || !unsafe { exists(hook, e) } {
                continue;
            }
            let cells = e.cells();
            let is_obj = !unsafe { has_native(hook, id::IS_ENTITY_AN_OBJECT) }
                || unsafe { cell(hook, id::IS_ENTITY_AN_OBJECT, &cells) } & 0xFF != 0;
            if !is_obj {
                continue;
            }
            let is_mission = (unsafe { cell(hook, id::IS_ENTITY_A_MISSION_ENTITY, &cells) } & 0xFF != 0)
                || (unsafe { cell(hook, id::GET_ENTITY_POPULATION_TYPE, &cells) } as u32 == 7);
            if !is_mission {
                continue;
            }
            let m = unsafe { cell(hook, id::GET_ENTITY_MODEL, &cells) };
            let p = unsafe { coords(hook, e) };
            if m == 0 || apart(here, p) > mission_radius {
                continue;
            }
            let h = unsafe { heading(hook, e) };
            let rot = unsafe { entity_rot(hook, e) };
            taken.push(e);
            out.push(entities::Seen::object(m, p, h, rot));
        }
    }
    entities::prioritize(&mut out, here, max_count);
    out
}

/// The most entities one neighbourhood can carry: the packet has to stay
/// small, and a client has to be able to draw them.
const MAX_REMOTE: usize = 24;
const MAX_STORY_REMOTE: usize = 64;

/// How often a client's own street is swept, and the most taken at once (a
/// deletion is not free, and a whole street at once is a hitch).
const SWEEP_EVERY: Duration = Duration::from_millis(500);
const SWEEP_MOST: usize = 6;
/// How often the log says what the sweeps found.
const SWEEP_NOTE: Duration = Duration::from_secs(10);
/// How many cars the player has driven are remembered as the player's own.
const MINE_MOST: usize = 8;
/// The host's street as drawn here reaches this far past the outermost thing
/// the host sent, and is never less than [`STREET_LEAST`] in radius, in metres.
const STREET_MARGIN: f32 = 15.0;
const STREET_LEAST: f32 = 40.0;

/// Where the host's street is drawn on a client: the circle (centre and
/// radius, on the ground plane) around what the host last sent.  Only there
/// is the client's own street taken away: anywhere else nothing of the host's
/// would stand in its place, and the client would be left an empty city.
fn host_street(spots: &[[f32; 3]]) -> Option<([f32; 2], f32)> {
    if spots.is_empty() || spots.iter().flatten().any(|v| !v.is_finite()) {
        return None;
    }
    let n = spots.len() as f32;
    let centre = [spots.iter().map(|p| p[0]).sum::<f32>() / n, spots.iter().map(|p| p[1]).sum::<f32>() / n];
    let reach = spots
        .iter()
        .map(|p| ((p[0] - centre[0]).powi(2) + (p[1] - centre[1]).powi(2)).sqrt())
        .fold(0.0f32, f32::max);
    Some((centre, (reach + STREET_MARGIN).max(STREET_LEAST)))
}

/// Whether `p` is on that street.
fn on_street(street: ([f32; 2], f32), p: [f32; 3]) -> bool {
    let (centre, radius) = street;
    ((p[0] - centre[0]).powi(2) + (p[1] - centre[1]).powi(2)).sqrt() <= radius
}

/// The engine's population types that are its own random street life: GTA V's
/// permanent, parked, patrol, scenario and ambient kinds.  7 is a mission's
/// own, which is also what anything a script made reads as: this mod's
/// puppets, trainer bodyguards and spawns, a story mission's cast.
const RANDOM_POPULATION: std::ops::RangeInclusive<u32> = 1..=5;

/// Takes the game's own pedestrians and traffic off a client's street, a few
/// at a time: the per-frame density natives of [`quiet_city`] only hold on the
/// frames the mod runs on, which under larp and VIctory is not all of them, so
/// the client's city kept filling in beside the host's and it drew both.
/// Only the engine's random population goes, and only on `street`, where the
/// host's is drawn in its place (see [`host_street`]); `keep` (what this mod
/// made, and the cars the player has driven), the player, the car the player
/// is in, whoever rides in a car that stays, other players, and anything a
/// script or a mission owns are left alone.  Returns how many it took, and
/// the census by population type of what is around the player.
unsafe fn sweep_city(
    hook: &Hook,
    ped: Entity,
    radius: f32,
    keep: &[Entity],
    street: ([f32; 2], f32),
) -> (usize, [u16; 9]) {
    let mut census = [0u16; 9];
    if !ped.valid() {
        return (0, census);
    }
    let here = unsafe { coords(hook, ped) };
    let own = unsafe { vehicle_in(hook, ped) };
    let mut found: Vec<Entity> = Vec::new();
    for (native, third) in [
        (id::GET_PED_NEARBY_PEDS, Some((-1i64) as u64)),
        (id::GET_PED_NEARBY_VEHICLES, None),
    ] {
        match unsafe { scan_managed(hook, native, ped, third) } {
            Some(list) => found.extend(list),
            None if native == id::GET_PED_NEARBY_PEDS => unsafe { closest_peds(hook, here, radius, &mut found) },
            None => unsafe { closest_vehicles(hook, here, radius, &mut found) },
        }
    }
    let mut taken = 0;
    let mut seen: Vec<Entity> = Vec::new();
    for e in found {
        if e == ped || Some(e) == own || keep.contains(&e) || seen.contains(&e) || !unsafe { exists(hook, e) } {
            continue;
        }
        seen.push(e);
        let cells = e.cells();
        let a_ped = unsafe { cell(hook, id::IS_ENTITY_A_PED, &cells) } & 0xFF != 0;
        let a_vehicle = unsafe { cell(hook, id::IS_ENTITY_A_VEHICLE, &cells) } & 0xFF != 0;
        if !a_ped && !a_vehicle {
            continue;
        }
        if a_ped && unsafe { cell(hook, id::IS_PED_A_PLAYER, &cells) } & 0xFF != 0 {
            continue;
        }
        // Whoever rides with the player stays, and so does whoever rides in
        // a car that is kept.
        if a_ped
            && let Some(car) = unsafe { vehicle_in(hook, e) }
            && (Some(car) == own || keep.contains(&car))
        {
            continue;
        }
        let at = unsafe { coords(hook, e) };
        if apart(here, at) > radius {
            continue;
        }
        let kind = unsafe { cell(hook, id::GET_ENTITY_POPULATION_TYPE, &cells) } as u32;
        census[(kind as usize).min(8)] += 1;
        if !RANDOM_POPULATION.contains(&kind) || !on_street(street, at) || taken >= SWEEP_MOST {
            continue;
        }
        // As a trainer deletes one (tested there): ours first, then gone by
        // its own native, and by the generic one if that left it standing.
        let mut reference = e;
        unsafe {
            call(hook, id::SET_ENTITY_AS_MISSION_ENTITY, &[cells[0], cells[1], 1, 1]);
            let native = if a_ped { id::DELETE_PED } else { id::DELETE_VEHICLE };
            call(hook, native, &[&mut reference as *mut Entity as u64]);
            if exists(hook, e) {
                delete(hook, e);
            }
        }
        taken += 1;
    }
    (taken, census)
}

/// Holds the game's own pedestrians and traffic at zero for this frame, so a
/// client draws the host's street instead of a second copy of its own.  The
/// natives are per-frame: stop calling them and the city comes back on its own.
unsafe fn quiet_city(hook: &Hook) {
    let zero = u64::from(0.0f32.to_bits());
    unsafe {
        call(hook, id::SET_PED_DENSITY_MULTIPLIER_THIS_FRAME, &[zero]);
        call(hook, id::SET_SCENARIO_PED_DENSITY_MULTIPLIER_THIS_FRAME, &[zero]);
        call(hook, id::SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME, &[zero]);
        call(hook, id::SET_RANDOM_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME, &[zero]);
    }
}

fn apart(a: [f32; 3], b: [f32; 3]) -> f32 {
    let (dx, dy, dz) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

// ---- The game's own ped create ---------------------------------------------
//
// ViceHook's `spawnPed` finds the calling script program through the game's TLS
// block at gs:[0x58][16]. On this build the game keeps it on another slot, so
// the call comes back FALSE every time (a trainer ran into the same wall and
// wrote the sequence itself, `src/spawn.cpp`). This is that sequence, for the
// one build ViceHook supports: find the program on any TLS slot, take the ped
// create-task token of its type table, call the game's async create native,
// hold the task, wait for status 5, read the entity out of it and let go.
// Nothing is hooked and nothing is allocated: the mod stays a guest.
mod create {
    use super::*;

    /// The game's PE timestamp: the only build ViceHook supports (1.0.2.1).
    const BUILD: u32 = 1_794_606_036;
    /// The engine's strong-handle helpers (the known numbers, build 1.0.2.1).
    const PIN_RVA: u64 = 0x381_A110;
    const UNPIN_RVA: u64 = 0x205_D410;
    /// The ped and vehicle create-task types, and the game's async create
    /// natives (read off build 1.0.2.1).
    const PED_TASK: u64 = 0x50C4_00F3_3D4A_0D55;
    const VEHICLE_TASK: u64 = 0xB160_382E_3F59_FF92;
    const CREATE_PED: u64 = 0x84FA_C91E_D5FE_7B56;
    const CREATE_VEHICLE: u64 = 0xE964_9529_58DE_F7B3;
    /// A create still running after this is left held, never released.
    const MAX_FRAMES: u32 = 300;

    type FnStrong = unsafe extern "system" fn(*mut u64, *mut c_void);
    type FnGameBase = unsafe extern "system" fn() -> *mut c_void;

    /// The game's image base, through ViceHook's own `getGameBase`: the game is
    /// not this process's main module, so the module list cannot find it.
    /// 0 when the export is not there.
    unsafe fn game_base() -> u64 {
        let name: Vec<u16> = "ViceHook.dll".encode_utf16().chain(Some(0)).collect();
        let module = unsafe { GetModuleHandleW(name.as_ptr()) };
        if module.is_null() {
            return 0;
        }
        let Ok(symbol) = CString::new("getGameBase") else {
            return 0;
        };
        let found = unsafe { GetProcAddress(module, symbol.as_ptr() as *const u8) };
        if found.is_null() {
            return 0;
        }
        let ask: FnGameBase = unsafe { std::mem::transmute(found) };
        (unsafe { ask() }) as u64
    }

    /// Where the game image is, which TLS slot its script program lives on and
    /// the create-task token: learned once, then reused for every spawn.
    pub struct Spawner {
        image: Option<(u64, u64)>,
        slot: i32,
        token: Option<(u64, u32)>,
        vehicle_token: Option<(u64, u32)>,
    }

    impl Default for Spawner {
        fn default() -> Spawner {
            Spawner::new()
        }
    }

    impl Spawner {
        pub fn new() -> Spawner {
            Spawner { image: None, slot: -1, token: None, vehicle_token: None }
        }

        /// A ped of `key` at `p`: the game's own create path, else ViceHook's.
        pub fn ped(&mut self, hook: &Hook, key: u64, p: [f32; 3], heading: f32) -> Result<Entity, String> {
            match unsafe { self.create(hook, key, p, heading) } {
                Ok(entity) => Ok(entity),
                Err(why) => {
                    let mut entity = Entity::default();
                    let ok = unsafe { (hook.spawn_ped)(key, Vec3::at(p), heading, &mut entity) };
                    if ok != 0 && entity.valid() {
                        Ok(entity)
                    } else {
                        Err(why)
                    }
                }
            }
        }

        unsafe fn create(&mut self, hook: &Hook, key: u64, p: [f32; 3], heading: f32) -> Result<Entity, String> {
            let Some((lo, _)) = (unsafe { self.image() }) else {
                return Err("the game image was not found".into());
            };
            let pe = unsafe { rd32(lo + 0x3C) } as u64;
            let build = unsafe { rd32(lo + pe + 8) };
            if build != BUILD {
                return Err(format!("build {build} has no create table"));
            }
            let program = unsafe { self.program() };
            if program == 0 {
                return Err("no script program on any TLS slot".into());
            }
            let token = unsafe { self.token(program) };
            if token == 0 {
                return Err("this script program has no ped task type".into());
            }
            // The cells the game's own scripts pass (read off build 1.0.2.1):
            // model, position (two cells), heading, three flags, -15793149 as a
            // u32, two zero cells, then the type token.
            let mut cells = [0u64; 14];
            cells[0] = key;
            cells[1] = u64::from(p[0].to_bits()) | (u64::from(p[1].to_bits()) << 32);
            cells[2] = u64::from(p[2].to_bits());
            cells[3] = u64::from(heading.to_bits());
            cells[4] = 1;
            cells[6] = 1;
            cells[9] = u64::from((-15_793_149i32) as u32);
            cells[10] = 1;
            cells[13] = u64::from(token);
            unsafe { (hook.native_init)(CREATE_PED) };
            for cell in cells {
                unsafe { (hook.native_push)(cell) };
            }
            let ret = unsafe { (hook.native_call)() };
            let task = if ret.is_null() { 0 } else { unsafe { *ret } };
            unsafe { self.finish(hook, task) }
        }

        /// Holds the task, waits for it to finish and takes the entity out.
        unsafe fn finish(&mut self, hook: &Hook, task: u64) -> Result<Entity, String> {
            if task == 0 || !unsafe { readable(task, 0x40) } {
                return Err("the create native returned no task".into());
            }
            let Some((lo, _)) = (unsafe { self.image() }) else {
                return Err("the game image was not found".into());
            };
            let pin: FnStrong = unsafe { std::mem::transmute(lo + PIN_RVA) };
            let unpin: FnStrong = unsafe { std::mem::transmute(lo + UNPIN_RVA) };
            let mut holder = [0u64; 4];
            unsafe { pin(holder.as_mut_ptr(), task as *mut c_void) };
            let handle = holder[0] as u32;
            if handle == 0 {
                return Err("the task could not be held".into());
            }
            for _ in 0..MAX_FRAMES {
                let at = unsafe { self.resolve(handle) };
                if at != 0
                    && unsafe { readable(at, 0x40) }
                    && (unsafe { rd64(at + 16) } >> 16) & 0xFF == 5
                {
                    let error = unsafe { rd64(at + 32) };
                    let entity = Entity { a: unsafe { rd64(at + 40) }, b: unsafe { rd64(at + 48) } };
                    unsafe { unpin(holder.as_mut_ptr(), std::ptr::null_mut()) };
                    if error != 0 {
                        return Err("the game refused it".into());
                    }
                    return if entity.valid() {
                        Ok(entity)
                    } else {
                        Err("the task finished with no entity".into())
                    };
                }
                unsafe { (hook.script_wait)(0) };
            }
            // Releasing a running task corrupted the heap in ViceHook's tests:
            // leave it held.
            Err(format!("not done after {MAX_FRAMES} frames"))
        }

        /// Where the task's object is now: a strong handle moves with the GC.
        unsafe fn resolve(&mut self, handle: u32) -> u64 {
            if self.slot < 0 {
                return 0;
            }
            let block = unsafe { rd64(teb() + u64::from(self.slot as u32) * 8) };
            if block == 0 {
                return 0;
            }
            let heap = unsafe { rd64(block + 0x1470) };
            if heap == 0 {
                return 0;
            }
            let slots = unsafe { rd64(heap + 0x1610) };
            let stride = unsafe { rd32(heap + 0x161C) } as u64;
            if slots == 0 || stride == 0 {
                return 0;
            }
            let found = unsafe { rd64(slots + u64::from((handle >> 4) & 0xFF_FFFF) * stride) };
            found & 0x00FF_FFFF_FFFF_FFFF
        }

        /// The script program of the calling fiber, on whichever TLS slot it is.
        unsafe fn program(&mut self) -> u64 {
            if self.slot >= 0
                && let Some(program) = unsafe { self.program_via(self.slot) }
            {
                return program;
            }
            for slot in 0..128 {
                if let Some(program) = unsafe { self.program_via(slot) } {
                    self.slot = slot;
                    return program;
                }
            }
            0
        }

        unsafe fn program_via(&mut self, slot: i32) -> Option<u64> {
            let (lo, hi) = (unsafe { self.image() })?;
            let block = unsafe { rd64(teb() + u64::from(slot as u32) * 8) };
            let context = if block == 0 { 0 } else { unsafe { rd64(block + 0x1478) } };
            let vtable = if context == 0 { 0 } else { unsafe { rd64(context) } };
            if vtable < lo || vtable >= hi {
                return None;
            }
            let fourth = unsafe { rd64(vtable + 0x20) };
            if fourth < lo || fourth >= hi {
                return None;
            }
            let ask: unsafe extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(fourth) };
            let program = unsafe { ask(context) };
            if program == 0 {
                return None;
            }
            let count = unsafe { rd32(program + 0x144) };
            if count == 0 || count > 64 || !unsafe { readable(rd64(program + 0x148), 24) } {
                return None;
            }
            Some(program)
        }

        /// The ped create-task token, cached per program: the table is big.
        unsafe fn token(&mut self, program: u64) -> u32 {
            if let Some((cached, token)) = self.token
                && cached == program
            {
                return token;
            }
            let token = unsafe { token_of(program, PED_TASK) };
            if token != 0 {
                self.token = Some((program, token));
            }
            token
        }

        /// Where the game image is, read from its PE header.  The base is
        /// ViceHook's: this process's main module is the hook host
        /// (`victory.exe`), whose PE stamp is not the game's, so asking the
        /// module list what the main module is points at the wrong image and
        /// every RVA below (and the build gate) would be read there.
        unsafe fn image(&mut self) -> Option<(u64, u64)> {
            if let Some(range) = self.image {
                return Some(range);
            }
            let base = unsafe { game_base() };
            if base == 0 {
                return None;
            }
            let pe = unsafe { rd32(base + 0x3C) } as u64;
            if pe == 0 {
                return None;
            }
            let size = unsafe { rd32(base + pe + 0x18 + 0x38) } as u64;
            if size == 0 {
                return None;
            }
            let range = (base, base + size);
            self.image = Some(range);
            Some(range)
        }

        /// A vehicle of `key` at `p`, through the game's own async create.
        pub fn vehicle(&mut self, hook: &Hook, key: u64, p: [f32; 3], heading: f32) -> Result<Entity, String> {
            unsafe { self.new_vehicle(hook, key, p, heading) }
        }

        unsafe fn new_vehicle(&mut self, hook: &Hook, key: u64, p: [f32; 3], heading: f32) -> Result<Entity, String> {
            let Some((lo, _)) = (unsafe { self.image() }) else {
                return Err("the game image was not found".into());
            };
            let pe = unsafe { rd32(lo + 0x3C) } as u64;
            let stamp = unsafe { rd32(lo + pe + 8) };
            if stamp != BUILD {
                return Err(format!("this build has no create table ({stamp:08X})"));
            }
            let program = unsafe { self.program() };
            if program == 0 {
                return Err("no script program on any TLS slot".into());
            }
            let token = unsafe { self.token_for(program, VEHICLE_TASK) };
            if token == 0 {
                return Err("this script program has no vehicle task type".into());
            }
            // The known cells for a vehicle: model, two zeros, -1
            // in the high half, position, heading, 0x10100, two zeros, -1.0f
            // in the high half, two zeros, then the type token.
            let mut cells = [0u64; 14];
            cells[0] = key;
            cells[3] = 0xFFFF_FFFF_0000_0000;
            cells[4] = u64::from(p[0].to_bits()) | (u64::from(p[1].to_bits()) << 32);
            cells[5] = u64::from(p[2].to_bits());
            cells[6] = u64::from(heading.to_bits());
            cells[7] = 0x0100_0100;
            cells[10] = 0xBF80_0000_0000_0000;
            cells[13] = u64::from(token);
            unsafe { (hook.native_init)(CREATE_VEHICLE) };
            for cell in cells {
                unsafe { (hook.native_push)(cell) };
            }
            let ret = unsafe { (hook.native_call)() };
            let task = if ret.is_null() { 0 } else { unsafe { *ret } };
            unsafe { self.finish(hook, task) }
        }

        /// The vehicle create-task token, cached per program like the ped one.
        unsafe fn token_for(&mut self, program: u64, hash: u64) -> u32 {
            if hash == PED_TASK {
                return unsafe { self.token(program) };
            }
            if let Some((cached, token)) = self.vehicle_token
                && cached == program
            {
                return token;
            }
            let token = unsafe { token_of(program, hash) };
            if token != 0 {
                self.vehicle_token = Some((program, token));
            }
            token
        }

        /// Puts `item` (a weapon's hash) in `ped`'s inventory: the game's own
        /// item give, which is the one that reaches a story character's ped.
        /// The block and the cells are the known `giveItemRaw`, and the last
        /// cell is landing 0 -- equip it if there is room on the body.
        pub fn give(&mut self, hook: &Hook, ped: Entity, item: u32) -> Result<(), String> {
            if item == 0 {
                return Err("no weapon to give".into());
            }
            let program = unsafe { self.program() };
            if program == 0 {
                return Err("no script program on any TLS slot".into());
            }
            let token = unsafe { self.token_for(program, VEHICLE_TASK) };
            if token == 0 {
                return Err("this script program has no task type".into());
            }
            let [a, b] = ped.cells();
            // the known cells, in its order: the two zero qwords at the head
            // of the block, the item, its count (1, `-1` in the high half), the
            // reason the game's scripts use, then the landing.
            let cells = [
                a,
                b,
                0,
                0,
                u64::from(item),
                1 | (0xFFFF_FFFFu64 << 32),
                0xE4DF_46D5u64 << 32,
                1,
                0,
                u64::from(token),
            ];
            unsafe { (hook.native_init)(id::GIVE_ITEM_TO_PED) };
            for cell in cells {
                unsafe { (hook.native_push)(cell) };
            }
            let ret = unsafe { (hook.native_call)() };
            let task = if ret.is_null() { 0 } else { unsafe { *ret } };
            unsafe { self.settle(hook, task, "item give") }
        }

        /// Holds a task, waits for the game to have finished it, and lets it go:
        /// the same dance as a create, without an entity to read out.
        unsafe fn settle(&mut self, hook: &Hook, task: u64, what: &str) -> Result<(), String> {
            if task == 0 || !unsafe { readable(task, 0x40) } {
                return Err(format!("the {what} returned no task"));
            }
            let Some((lo, _)) = (unsafe { self.image() }) else {
                return Err("the game image was not found".into());
            };
            let pin: FnStrong = unsafe { std::mem::transmute(lo + PIN_RVA) };
            let unpin: FnStrong = unsafe { std::mem::transmute(lo + UNPIN_RVA) };
            let mut holder = [0u64; 4];
            unsafe { pin(holder.as_mut_ptr(), task as *mut c_void) };
            let handle = holder[0] as u32;
            if handle == 0 {
                return Err(format!("the {what} could not be held"));
            }
            for _ in 0..MAX_FRAMES {
                let at = unsafe { self.resolve(handle) };
                if at != 0 && unsafe { readable(at, 0x40) } {
                    let status = (unsafe { rd64(at + 16) } >> 16) & 0xFF;
                    if status >= 5 {
                        unsafe { unpin(holder.as_mut_ptr(), std::ptr::null_mut()) };
                        return if status == 5 {
                            Ok(())
                        } else {
                            Err(format!("the {what} failed (status {status})"))
                        };
                    }
                }
                unsafe { (hook.script_wait)(0) };
            }
            Err(format!("the {what} was still running"))
        }
    }

    /// The create-task token of `hash` in the script program's type table.
    unsafe fn token_of(program: u64, hash: u64) -> u32 {
        let table = unsafe { rd64(program + 0x148) };
        let count = unsafe { rd32(program + 0x144) };
        for index in 0..count.min(64) {
            let entry = table + u64::from(index) * 24;
            if !unsafe { readable(entry, 24) } {
                break;
            }
            let records = unsafe { rd64(rd64(entry) + 0x30) };
            let first = unsafe { rd32(entry + 0x10) };
            let end = unsafe { rd32(entry + 0x14) };
            if records == 0 || end <= first || end - first > 200_000 {
                continue;
            }
            let mut at = first;
            while at < end {
                let n = (end - at).min(1024);
                let block = records + u64::from(at - first) * 136;
                if !unsafe { readable(block, n as usize * 136) } {
                    break;
                }
                for t in 0..n {
                    if unsafe { rd64(block + u64::from(t) * 136 + 0x10) } == hash {
                        return at + t;
                    }
                }
                at += n;
            }
        }
        0
    }

    /// The game's TLS block of this OS thread: fibers move between threads at
    /// WAIT, so it is read every time rather than kept.
    fn teb() -> u64 {
        let block: u64;
        unsafe {
            std::arch::asm!("mov {}, qword ptr gs:[0x58]", out(reg) block, options(nostack, readonly));
        }
        block
    }
}

/// Whether every page of `p..p+n` is committed and readable.
unsafe fn readable(p: u64, n: usize) -> bool {
    const MEM_COMMIT: u32 = 0x1000;
    const PAGE_GUARD: u32 = 0x100;
    const PAGE_NOACCESS: u32 = 0x01;
    /// Every protection that allows a read.
    const READABLE: u32 = 0xEE;
    if p < 0x1_0000 {
        return false;
    }
    let Some(end) = p.checked_add(n as u64) else {
        return false;
    };
    let mut page = p & !0xFFF;
    while page < end {
        let mut info = std::mem::MaybeUninit::<MemoryBasicInformation>::zeroed();
        let got = unsafe { VirtualQuery(page as *const c_void, info.as_mut_ptr(), std::mem::size_of::<MemoryBasicInformation>()) };
        let info = unsafe { info.assume_init() };
        if got == 0
            || info.state != MEM_COMMIT
            || info.protect & (PAGE_GUARD | PAGE_NOACCESS) != 0
            || info.protect & READABLE == 0
        {
            return false;
        }
        page = page.saturating_add(0x1000);
    }
    true
}

unsafe fn rd64(p: u64) -> u64 {
    if unsafe { readable(p, 8) } {
        unsafe { (p as *const u64).read_unaligned() }
    } else {
        0
    }
}

unsafe fn rd32(p: u64) -> u32 {
    if unsafe { readable(p, 4) } {
        unsafe { (p as *const u32).read_unaligned() }
    } else {
        0
    }
}

// ---- Guns, rounds and what they take off -----------------------------------
//
// A shot is the one thing in this mod that cannot wait for the state packet: a
// burst is faster than ten packets a second, and a bullet that arrives with the
// next packet lands where the player was, not where they are.  So a round is an
// event of its own, sent the moment the trigger goes down, carrying the line the
// shooter's own game would trace -- muzzle, impact, weapon, damage.  Every other
// game fires that same round in its own world: the bullet, its flight, its
// impact and its damage are then the game's own, not a drawing of somebody
// else's, and they hit the copy of whatever the round went through.

/// The shortest gap between two rounds of one trigger hold: with `IS_PED_SHOOTING`
/// held down for a whole burst, this is what keeps one round from being sent
/// once a frame instead of once a shot.
const SHOT_GAP: Duration = Duration::from_millis(55);

/// How many of the other players' rounds are fired per pass, so a lobby whose
/// packets arrived all at once cannot stall the frame.
const MAX_REPLAY: usize = 24;

/// How fast a replicated round flies, in metres per second.  The game's own
/// bullets are faster than a frame, and this is the speed its scripts pass.
const BULLET_SPEED: f32 = 300.0;

/// What one round takes off when the game says nothing about its group.
const DEFAULT_DAMAGE: i32 = 22;

/// One round's damage, by the group the game itself puts the weapon in
/// (`GET_WEAPONTYPE_GROUP` answers `joaat("GROUP_…")`, checked in
/// game).  A shotgun is on the high side because one event is one blast; the
/// melee groups fire nothing at all.
const WEAPON_GROUPS: [(&str, i32); 11] = [
    ("GROUP_PISTOL", 18),
    ("GROUP_REVOLVER", 32),
    ("GROUP_SMG", 14),
    ("GROUP_RIFLE", 24),
    ("GROUP_REPEATER", 34),
    ("GROUP_MG", 20),
    ("GROUP_SHOTGUN", 55),
    ("GROUP_SNIPER", 80),
    ("GROUP_HEAVY", 90),
    ("GROUP_THROWN", 60),
    ("GROUP_MELEE", 0),
];

/// The game's 32-bit name hash: what a weapon's group is stored as.
fn joaat(name: &str) -> u32 {
    let mut hash = 0u32;
    for byte in name.bytes() {
        hash = hash.wrapping_add(u32::from(byte.to_ascii_lowercase()));
        hash = hash.wrapping_add(hash << 10);
        hash ^= hash >> 6;
    }
    hash = hash.wrapping_add(hash << 3);
    hash ^= hash >> 11;
    hash.wrapping_add(hash << 15)
}

/// A Vector3 as the natives take it: x and y in one cell, z in the next.
fn pack(p: [f32; 3]) -> [u64; 2] {
    [
        u64::from(p[0].to_bits()) | (u64::from(p[1].to_bits()) << 32),
        u64::from(p[2].to_bits()),
    ]
}

fn unpack(cells: [u64; 2]) -> [f32; 3] {
    [
        f32::from_bits(cells[0] as u32),
        f32::from_bits((cells[0] >> 32) as u32),
        f32::from_bits(cells[1] as u32),
    ]
}

/// The weapon in a ped's hands, as a hash (`0` when bare-handed).
unsafe fn weapon_of(hook: &Hook, ped: Entity) -> u32 {
    let [a, b] = ped.cells();
    let mut out = [0u64; 2];
    let at = out.as_mut_ptr() as u64;
    unsafe { call(hook, id::GET_CURRENT_PED_WEAPON, &[a, b, at, 0, 0]) };
    (out[0] & 0xFFFF_FFFF) as u32
}

/// The gun a player has in hand and whether they are firing it, as the state
/// packet carries them.
unsafe fn gun_of(hook: &Hook, ped: Entity) -> Gun {
    let [a, b] = ped.cells();
    let shooting = unsafe { cell(hook, id::IS_PED_SHOOTING, &[a, b]) } & 0xFF != 0;
    Gun { w: unsafe { weapon_of(hook, ped) }, sg: shooting }
}

/// The way an entity is facing: the line its shot goes down.
unsafe fn forward(hook: &Hook, e: Entity) -> [f32; 3] {
    let [a, b] = e.cells();
    let ret = unsafe { call(hook, id::GET_ENTITY_FORWARD_VECTOR, &[a, b]) };
    if ret.is_null() {
        return [1.0, 0.0, 0.0];
    }
    unsafe { unpack([*ret, *ret.add(1)]) }
}

/// Where a line from `from` to `to` first hits something, ignoring `ignore`,
/// along with the entity handle if one was struck.
unsafe fn probe_entity(hook: &Hook, from: [f32; 3], to: [f32; 3], ignore: Entity) -> Option<([f32; 3], Entity)> {
    let [fxy, fz] = pack(from);
    let [txy, tz] = pack(to);
    let [ia, ib] = ignore.cells();
    let handle = unsafe {
        cell(
            hook,
            id::START_SHAPE_TEST_LOS,
            &[fxy, fz, txy, tz, (-1i64) as u64, ia, ib, 7],
        )
    };
    if handle == 0 {
        return None;
    }
    let mut hit = [0u64; 2];
    let mut end = [0u64; 2];
    let mut normal = [0u64; 2];
    let mut entity = [0u64; 2];
    let status = unsafe {
        cell(
            hook,
            id::GET_SHAPE_TEST_RESULT,
            &[
                handle,
                hit.as_mut_ptr() as u64,
                end.as_mut_ptr() as u64,
                normal.as_mut_ptr() as u64,
                entity.as_mut_ptr() as u64,
                0,
            ],
        )
    };
    // 2 is "complete": 0 is still running, 1 is nothing in the way.
    if status != 2 || hit[0] & 0xFF == 0 {
        return None;
    }
    Some((unpack(end), Entity { a: entity[0], b: entity[1] }))
}

/// Where a line from `from` to `to` first hits something, ignoring `ignore`.
unsafe fn probe(hook: &Hook, from: [f32; 3], to: [f32; 3], ignore: Entity) -> Option<[f32; 3]> {
    unsafe { probe_entity(hook, from, to, ignore) }.map(|(p, _)| p)
}

/// What one round of `weapon` takes off, from the game's own weapon group.
unsafe fn damage_of(hook: &Hook, weapon: u32) -> i32 {
    if weapon == 0 {
        return 0;
    }
    let group = unsafe { cell(hook, id::GET_WEAPONTYPE_GROUP, &[u64::from(weapon)]) } as u32;
    damage_in_group(group)
}

/// One round's damage for a weapon group hash.
fn damage_in_group(group: u32) -> i32 {
    for (name, damage) in WEAPON_GROUPS {
        if joaat(name) == group {
            return damage;
        }
    }
    DEFAULT_DAMAGE
}

/// The round this game would fire right now: traced along the 3D gameplay
/// camera ray (falling back to the ped's forward vector when unavailable),
/// while leaving the ped's chest as the visual muzzle origin.
unsafe fn aimed_shot(hook: &Hook, ped: Entity, gun: Gun) -> (Shot, Option<Entity>) {
    let at = unsafe { coords(hook, ped) };
    let (trace_origin, dir) = match unsafe { cam_aim_ray(hook, at) } {
        Some((cam_pos, cam_dir)) => ([cam_pos[0] + cam_dir[0] * 1.5, cam_pos[1] + cam_dir[1] * 1.5, cam_pos[2] + cam_dir[2] * 1.5], cam_dir),
        None => {
            let f = unsafe { forward(hook, ped) };
            ([at[0] + f[0] * 0.6, at[1] + f[1] * 0.6, at[2] + 1.15], f)
        }
    };
    let muzzle = [at[0] + dir[0] * 0.6, at[1] + dir[1] * 0.6, at[2] + 1.15];
    let far = [
        trace_origin[0] + dir[0] * 160.0,
        trace_origin[1] + dir[1] * 160.0,
        trace_origin[2] + dir[2] * 160.0,
    ];
    let (end, hit_ent) = match unsafe { probe_entity(hook, trace_origin, far, ped) } {
        Some((p, e)) => (p, e.valid().then_some(e)),
        None => (far, None),
    };
    (Shot::new(gun.w, muzzle, end, unsafe { damage_of(hook, gun.w) }), hit_ent)
}

/// Fires one round of another player's in this world, ignoring the puppet that
/// stands for them (a bullet must not be stopped by the sender's own double).
unsafe fn shoot_bullet(hook: &Hook, shot: Shot, ignore: Entity) {
    let [oxy, oz] = pack(shot.o);
    let [pxy, pz] = pack(shot.p);
    let [ia, ib] = ignore.cells();
    unsafe {
        call(
            hook,
            id::SHOOT_BULLET,
            &[
                oxy,
                oz,
                pxy,
                pz,
                u64::from(shot.dm as u32),
                0,
                u64::from(shot.w),
                0,
                0,
                1,
                u64::from(BULLET_SPEED.to_bits()),
                1,
                ia,
                ib,
                0,
                0,
            ],
        );
    }
}

/// Fires the rounds the other players fired, here.  A round whose weapon this
/// game does not know, or that takes nothing off, is dropped: a bullet is the
/// game's, and a hash it cannot fire is not one.
unsafe fn replay_shots(hook: &Hook, shared: &Shared, puppets: &HashMap<String, Puppet>) {
    for (from, shot) in shared.take_shots().into_iter().take(MAX_REPLAY) {
        if shot.w == 0 || shot.dm <= 0 {
            continue;
        }
        let ignore = puppets
            .get(&from)
            .map(|puppet| puppet.entity)
            .unwrap_or_default();
        unsafe { shoot_bullet(hook, shot, ignore) };
    }
}

/// Host side: applies damage reported by a client against replicated host NPCs
/// and vehicles so a friend's shots count toward the host's active story mission.
unsafe fn apply_coop_hits(hook: &Hook, shared: &Shared, ped: Entity) {
    let hits = shared.take_hits_in();
    if hits.is_empty() || shared.status().role != "host" {
        return;
    }
    let mut ped_pool: Option<Vec<Entity>> = None;
    let mut veh_pool: Option<Vec<Entity>> = None;
    let own_car = if ped.valid() { unsafe { vehicle_in(hook, ped) } } else { None };
    for (_from, hit) in hits.into_iter().take(MAX_REPLAY) {
        if hit.dm <= 0 || hit.m == 0 {
            continue;
        }
        if hit.k == entities::PED {
            let pool = ped_pool.get_or_insert_with(|| {
                let mut list = unsafe { world_entities(hook, VH_WORLD_PEDS, 256) };
                if list.is_empty()
                    && ped.valid()
                    && let Some(found) = unsafe { scan_managed(hook, id::GET_PED_NEARBY_PEDS, ped, Some((-1i64) as u64)) }
                {
                    list = found;
                }
                list
            });
            let mut best: Option<(Entity, bool, bool, f32, [f32; 3])> = None;
            for e in pool.iter() {
                if *e == ped || !unsafe { exists(hook, *e) } {
                    continue;
                }
                let cells = e.cells();
                if unsafe { cell(hook, id::GET_ENTITY_MODEL, &cells) } != hit.m {
                    continue;
                }
                if unsafe { cell(hook, id::IS_PED_A_PLAYER, &cells) } & 0xFF != 0 {
                    continue;
                }
                let at = unsafe { coords(hook, *e) };
                let dist = apart(at, hit.p);
                if dist > 7.0 {
                    continue;
                }
                let alive = !unsafe { is_dead(hook, *e) };
                let is_mission = (unsafe { cell(hook, id::IS_ENTITY_A_MISSION_ENTITY, &cells) } & 0xFF != 0)
                    || (unsafe { cell(hook, id::GET_ENTITY_POPULATION_TYPE, &cells) } as u32 == 7);
                let better = match best {
                    None => true,
                    Some((_, b_alive, b_ms, b_dist, _)) => {
                        (alive && !b_alive)
                            || (alive == b_alive && is_mission && !b_ms)
                            || (alive == b_alive && is_mission == b_ms && dist < b_dist)
                    }
                };
                if better {
                    best = Some((*e, alive, is_mission, dist, at));
                }
            }
            if let Some((target, _, _, _, at)) = best {
                let [ta, tb] = target.cells();
                if unsafe { has_native(hook, id::APPLY_DAMAGE_TO_PED) } {
                    let [pa, pb] = if ped.valid() { ped.cells() } else { [0, 0] };
                    // APPLY_DAMAGE_TO_PED(Entity, int, int, Entity, BOOL, Hash)
                    unsafe {
                        call(
                            hook,
                            id::APPLY_DAMAGE_TO_PED,
                            &[ta, tb, hit.dm as u32 as u64, 1, pa, pb, 1, u64::from(hit.w)],
                        );
                    }
                } else {
                    // Fallback impact shot when APPLY_DAMAGE_TO_PED is unavailable.
                    let end = [at[0], at[1], at[2] + 0.8];
                    let origin = [at[0], at[1], at[2] + 1.1];
                    unsafe { shoot_bullet(hook, Shot::new(hit.w, origin, end, hit.dm), ped) };
                }
            }
        } else if hit.k == entities::VEHICLE {
            let pool = veh_pool.get_or_insert_with(|| {
                let mut list = unsafe { world_entities(hook, VH_WORLD_VEHICLES, 256) };
                if list.is_empty()
                    && ped.valid()
                    && let Some(found) = unsafe { scan_managed(hook, id::GET_PED_NEARBY_VEHICLES, ped, None) }
                {
                    list = found;
                }
                list
            });
            let mut best: Option<(Entity, bool, f32, [f32; 3])> = None;
            for e in pool.iter() {
                if Some(*e) == own_car || !unsafe { exists(hook, *e) } {
                    continue;
                }
                let cells = e.cells();
                if unsafe { cell(hook, id::GET_ENTITY_MODEL, &cells) } != hit.m {
                    continue;
                }
                let at = unsafe { coords(hook, *e) };
                let dist = apart(at, hit.p);
                if dist > 10.0 {
                    continue;
                }
                let is_mission = (unsafe { cell(hook, id::IS_ENTITY_A_MISSION_ENTITY, &cells) } & 0xFF != 0)
                    || (unsafe { cell(hook, id::GET_ENTITY_POPULATION_TYPE, &cells) } as u32 == 7);
                let better = match best {
                    None => true,
                    Some((_, b_ms, b_dist, _)) => (is_mission && !b_ms) || (is_mission == b_ms && dist < b_dist),
                };
                if better {
                    best = Some((*e, is_mission, dist, at));
                }
            }
            if let Some((target, _, _, at)) = best {
                let cur_hp = unsafe { engine_health(hook, target) };
                let loss = (hit.dm as f32 * 4.0).max(20.0);
                unsafe { set_engine_health(hook, target, (cur_hp - loss).max(-100.0)) };
                if (0..6).contains(&hit.ty) && unsafe { has_native(hook, id::SET_VEHICLE_TYRE_BURST) } {
                    let [va, vb] = target.cells();
                    unsafe {
                        call(
                            hook,
                            id::SET_VEHICLE_TYRE_BURST,
                            &[va, vb, u64::from(hit.ty as u32), 1, u64::from(1000.0f32.to_bits())],
                        );
                    }
                }
                let end = [at[0], at[1], at[2] + 0.5];
                let origin = [at[0], at[1], at[2] + 1.2];
                unsafe { shoot_bullet(hook, Shot::new(hit.w, origin, end, hit.dm), ped) };
            }
        }
    }
}

/// Gives a puppet the weapon the player it stands for is carrying, and puts it
/// in its hands.  `true` once the game has taken it.
unsafe fn arm_puppet(hook: &Hook, spawner: &mut create::Spawner, ped: Entity, weapon: u32) -> bool {
    if weapon == 0 || !ped.valid() {
        return false;
    }
    if spawner.give(hook, ped, weapon).is_err() {
        return false;
    }
    let [a, b] = ped.cells();
    let ammo = unsafe { cell(hook, id::GET_PED_AMMO_TYPE, &[a, b, u64::from(weapon)]) } as u32;
    if ammo != 0 {
        unsafe { call(hook, id::SET_PED_AMMO, &[a, b, u64::from(ammo), 999, 0]) };
    }
    unsafe { call(hook, id::SET_CURRENT_PED_WEAPON, &[a, b, u64::from(weapon), 1, 0, 0, 0, 0]) };
    true
}

/// Puts a ped's health where the host's game says it is: what makes a copy of
/// the host's ped fall over when the host's does.
unsafe fn set_health(hook: &Hook, e: Entity, hp: i32) {
    let [a, b] = e.cells();
    unsafe {
        call(
            hook,
            id::SET_ENTITY_HEALTH,
            &[a, b, u64::from(hp.max(0) as u32), 0, 0, 0, 0],
        )
    };
}

/// Lets a ped take damage: a copy of the host's ped is not the invincible
/// mission entity a player's puppet is.
unsafe fn damageable(hook: &Hook, e: Entity) {
    let [a, b] = e.cells();
    unsafe { call(hook, id::SET_ENTITY_INVINCIBLE, &[a, b, 0]) };
}

/// What this game fires while the trigger is held.
#[derive(Debug)]
struct Gunplay {
    /// When the last round was sent, so a held trigger is not one round a frame.
    last: Instant,
    /// Last shot impact position and timestamp for explosion sync detection.
    last_impact: Option<([f32; 3], Instant)>,
}

impl Gunplay {
    fn new() -> Gunplay {
        Gunplay { last: Instant::now() - SHOT_GAP, last_impact: None }
    }

    fn last_impact(&self) -> Option<([f32; 3], Instant)> {
        self.last_impact
    }

    /// Sends this game's round when the trigger is down, and emits a co-op
    /// [`Hit`] report when a client shoots a replicated host NPC or vehicle.
    unsafe fn fire(
        &mut self,
        hook: &Hook,
        shared: &Shared,
        ped: Entity,
        gun: Gun,
        remotes: &HashMap<usize, Remote>,
        cfg: &Config,
        now: Instant,
    ) {
        if gun.w == 0 || !gun.sg || now.duration_since(self.last) < SHOT_GAP {
            return;
        }
        let status = shared.status();
        if !status.enabled || !status.connected {
            return;
        }
        self.last = now;
        let (shot, hit_ent) = unsafe { aimed_shot(hook, ped, gun) };
        self.last_impact = Some((shot.p, now));
        shared.fire(shot);
        if cfg.story_coop && status.role == "client" && shot.dm > 0 {
            let mut matched = hit_ent.and_then(|t| remotes.values().find(|r| r.entity == t));
            if matched.is_none()
                && let Some(aimed) = unsafe { free_aim_entity(hook) }
            {
                matched = remotes.values().find(|r| r.entity == aimed);
            }
            if let Some(remote) = matched {
                let at = unsafe { coords(hook, remote.entity) };
                let mut hit = Hit::new(remote.seen.m, at, shot.w, shot.dm, remote.seen.k, remote.seen.ms);
                if remote.seen.k == entities::VEHICLE {
                    let cur_ty = unsafe { tyre_burst_mask(hook, remote.entity) };
                    let newly_burst = cur_ty & !remote.tyres;
                    if newly_burst != 0 {
                        hit = hit.with_tyre(newly_burst.trailing_zeros() as i8);
                    }
                }
                shared.push_hit_out(hit);
            }
        }
    }
}

// ---- The mod's own state ---------------------------------------------------

static HOOK: OnceLock<Hook> = OnceLock::new();
static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();
static CONFIG: OnceLock<Config> = OnceLock::new();
static LIVE: OnceLock<Arc<Live>> = OnceLock::new();
static HUD: AtomicBool = AtomicBool::new(true);

/// The key held down to show the player list, as a virtual-key code (`0`: no
/// key).  Set from `players_key` when the mod boots.
static LIST_KEY: AtomicU32 = AtomicU32::new(0);
/// Key that toggles the HUD status line (`f3` default).
static HUD_KEY: AtomicU32 = AtomicU32::new(0x72);
/// Host manual cutscene stream key (`end` default).
static CUTSCENE_KEY: AtomicU32 = AtomicU32::new(0x23);
/// Client rally / board host vehicle key (`f12` default).
static RALLY_KEY: AtomicU32 = AtomicU32::new(0x7B);
/// Tactical world ping key (`b` default).
static PING_KEY: AtomicU32 = AtomicU32::new(0x42);
/// Desired host media stream mode (`StreamMode as u8`).
static HOST_STREAM_MODE: AtomicU8 = AtomicU8::new(0);
/// Set on plugin unload so media background threads stop promptly.
static STOP_MEDIA: AtomicBool = AtomicBool::new(false);
static LAST_NOTE: Mutex<String> = Mutex::new(String::new());
static LAST_SPAWN: Mutex<String> = Mutex::new(String::new());

// ---- Making a puppet move itself ------------------------------------------
//
// A puppet that is only placed every packet slides: the model has no gait.  The
// engine animates what it moves itself, so a replicated ped is given a walk task
// to the packet's position and a replicated car is given a driver and a drive
// task -- the packets steer instead of carrying.  Placement is what is left for
// what the game cannot walk its way out of: a teleport, a ped stuck behind a
// wall, a car that ended up where a driver cannot get out of.

/// How far a walking puppet may be from the packet's position before it is put
/// there: past this, walking the error away would take longer than hiding it.
const WALK_RESYNC: f32 = 8.0;
/// How far a packet must have moved before the ped is tasked again: one task per
/// packet restarts the gait ten times a second, which reads as a stutter.
const WALK_STEP: f32 = 1.5;
/// The shortest time between two walk tasks.
const WALK_COMMAND: Duration = Duration::from_millis(500);
/// How far past the peer a double's walk is aimed: it must never arrive, or it
/// stands at the end of a finished task.  Long, too, because a walk of a metre
/// is one the engine does not start.
const STRIDE_AHEAD: f32 = 60.0;
/// A walk is given again when less than this is left of it: a double that
/// reaches the far point stands there with its task finished.
const STRIDE_LEFT: f32 = 24.0;
/// The shortest time between two walk tasks: a task given again restarts the
/// gait, so a double is never re-aimed more often than this.
const STRIDE_PAUSE: Duration = Duration::from_millis(300);
/// A peer who has turned this far (radians) is walking somewhere else.
const STRIDE_TURN: f32 = 0.45;
/// A walk in a straight line is given again well before the task's own time
/// limit (`20_000` ms, the time the earlier engines warp a ped to its target
/// after).
const STRIDE_RENEW: Duration = Duration::from_secs(8);
/// `gait=4`: how far a double on its own legs may stray before it is put back.
const LOOSE_GAP: f32 = 1.0;

/// The locomotion state `gait=2` and `3` force for a pace.
fn motion_of(pace: Pace) -> u64 {
    match pace {
        Pace::Walk => id::MOTION_WALK,
        Pace::Run => id::MOTION_RUN,
        Pace::Sprint => id::MOTION_SPRINT,
    }
}

/// The walk a double was last given: its gait, the way it goes (the angle of
/// its velocity on the ground) and when, so it is given again only for cause.
struct Stride {
    pace: Pace,
    way: f32,
    at: Instant,
    /// The far point it is aimed at.
    to: [f32; 3],
}

// ---- The legs test ---------------------------------------------------------
//
// `legs_test=1`: a double of our own, with no lobby and nothing dialled, that
// walks, runs and sprints a line in front of the player while the mod goes
// through every way of giving a double legs (`legs::TOUR`), one lap each.  The
// screen says which way is on; `ViceHook.log` says what the engine made of it.

/// How far the player may go from the line before it is laid again (where they
/// next stand still).
const LEGS_REACH: f32 = 12.0;
/// How far the ground under the lines may be from the ground under the player:
/// the copies are drawn at the player's height, so past it they float (off a
/// deck) or sink (up a slope).
const LEGS_FLAT: f32 = 0.6;
/// How often the ground along the lines is sampled, in metres.
const LEGS_SAMPLE: f32 = 2.0;
/// The far copy's model: a gang member's, the one trainer bodyguards
/// are made of -- and they follow the player on a movement task.  Beside the
/// near copy (the model other players are drawn with), it tells a model that
/// will not walk from a way of walking it that does not work.
const LEGS_STREET_MODEL: &str = "g_m_m_guardia_00";
/// How long the player must have stood still for a line to be laid, and how
/// many steps they must have taken before the first one.
const LEGS_REST: Duration = Duration::from_millis(1500);
const LEGS_STEPS: u32 = 4;

struct LegsTest {
    line: Option<legs::Anchor>,
    /// The second line, a little further out, for the far copy.
    far: Option<legs::Anchor>,
    /// The probe of the line in use, and when the tour began after it: until
    /// then the copies stand at the ends of their lines.
    probe: Probe,
    tour_from: Option<Instant>,
    /// How many lines have been laid: part of the double's id, so a new line
    /// is a new double and not the old one dragged across the map.
    laid: u32,
    /// When the line in use was laid: the test starts again with each line.
    began: Instant,
    /// Where the player last stood, and since when: a line is laid in front of
    /// a player who is standing, not one running or driving past.
    rest: Option<[f32; 3]>,
    rest_since: Instant,
    /// How many steps the player has been seen to take on foot.  A line waits
    /// for a few: a ped that has only ever stood still is a loading screen.
    steps: u32,
    /// The lap last written to the log.
    lap: Option<u32>,
    /// Why the last spot was refused, while the player still stands on it.
    refused: Option<String>,
}

impl LegsTest {
    fn new(now: Instant) -> LegsTest {
        LegsTest {
            line: None,
            far: None,
            probe: Probe::new(0, now, &legs::SHORT_TRIALS),
            tour_from: None,
            laid: 0,
            began: now,
            rest: None,
            rest_since: now,
            steps: 0,
            lap: None,
            refused: None,
        }
    }

    /// The ids the two test doubles go by among the peers.
    fn uid(&self) -> String {
        format!("legs-test-{}", self.laid)
    }

    fn uid_far(&self) -> String {
        format!("legs-test-{}-b", self.laid)
    }

    /// Where each copy stands while the probe runs (the first packet of its
    /// line), and where its trials send it: `(uid, start, heading, point)`.
    fn copies(&self) -> Vec<(String, [f32; 3], f32, [f32; 3])> {
        let mut out = Vec::new();
        for (uid, anchor, mirror) in [(self.uid(), self.line, false), (self.uid_far(), self.far, true)] {
            let Some(anchor) = anchor else { continue };
            let (start, h, _) = anchor.packet_on(0.0, mirror);
            let s = if mirror { legs::LINE } else { 0.0 };
            let (point, _) = anchor.pose(legs::trial_reach(s), 1.0);
            out.push((uid, start, h, point));
        }
        out
    }
}

// ---- The probe ---------------------------------------------------------------
//
// Before the tour, each of the probe's trials is given to the two copies (the last
// to a pedestrian of the street), which stand at the ends of their lines and
// are not placed while it runs; what the engine made of each is written to the
// legs test's log, one line per ped, and the copies are put back on their
// spots between two trials.

/// How long the probe waits for both copies before it runs with one.
const PROBE_WAIT: Duration = Duration::from_secs(8);
/// How long the copies stand before the first order: a ped is not given an
/// order in the frames it is being made in.
const PROBE_SETTLE: Duration = Duration::from_secs(1);
/// How long it waits for any copy before it gives up and lets the tour run.
const PROBE_GIVE_UP: Duration = Duration::from_secs(25);
/// Where the probe looks for a pedestrian of the street, around the player.
const STREET_REACH: f32 = 60.0;
/// The follow trial's offsets from the player (right, forward), near copy and
/// far copy: behind them, one on each side, as a trainer lays out its guards.
const FOLLOW_OFFSETS: [[f32; 2]; 2] = [[-1.2, -1.5], [1.2, -1.5]];

/// One ped in a trial.
struct Trialled {
    /// The copy's id among the peers; empty for the street's pedestrian.
    uid: String,
    name: &'static str,
    ped: Entity,
    tally: legs::Tally,
}

struct Probe {
    /// The line it is for (`LegsTest::laid`), and the trials it gives.
    laid: u32,
    trials: &'static [legs::Trial],
    /// When it began waiting for the copies, when they were all there (or
    /// the wait for the second one ran out), and when it began giving orders.
    since: Instant,
    ready: Option<Instant>,
    began: Option<Instant>,
    /// The trial on, by index, and the peds in it.
    on: Option<usize>,
    peds: Vec<Trialled>,
    /// Whether this trial's statuses a second in have been read.
    later: bool,
    done: bool,
}

impl Probe {
    fn new(laid: u32, now: Instant, trials: &'static [legs::Trial]) -> Probe {
        Probe {
            laid,
            trials,
            since: now,
            ready: None,
            began: None,
            on: None,
            peds: Vec::new(),
            later: false,
            done: false,
        }
    }

    /// The trial on and how far into it, for the screen.
    fn showing(&self, now: Instant) -> Option<(usize, f32)> {
        let began = self.began?;
        if self.done {
            return None;
        }
        legs::trial_at(now.duration_since(began).as_secs_f32(), self.trials.len())
    }
}

/// A pedestrian of the street near `p` to give the walk order to: on foot,
/// alive, not a player, not a mission entity (trainer bodyguards and this
/// mod's doubles are), and with flat, open ground [`legs::TRIAL_REACH`] metres
/// away from it in some direction.  The point is the one in front of it if it
/// stands, behind it if it is walking: a walk that turns back is not its own.
unsafe fn street_ped(hook: &Hook, player: Entity, p: [f32; 3], skip: &[Entity]) -> Option<(Entity, [f32; 3])> {
    let mut found = Vec::new();
    match unsafe { scan_managed(hook, id::GET_PED_NEARBY_PEDS, player, Some((-1i64) as u64)) } {
        Some(list) => found.extend(list),
        None => unsafe { closest_peds(hook, p, STREET_REACH, &mut found) },
    }
    let mut best: Option<(f32, Entity, [f32; 3])> = None;
    for e in found {
        if e == player || skip.contains(&e) || !unsafe { exists(hook, e) } {
            continue;
        }
        let cells = e.cells();
        let yes = |native: u64, rest: &[u64]| {
            let mut all = cells.to_vec();
            all.extend_from_slice(rest);
            (unsafe { cell(hook, native, &all) }) & 0xFF != 0
        };
        if !yes(id::IS_ENTITY_A_PED, &[])
            || yes(id::IS_PED_A_PLAYER, &[])
            || !yes(id::IS_PED_HUMAN, &[])
            || yes(id::IS_ENTITY_A_MISSION_ENTITY, &[])
            || unsafe { riding(hook, e) || dead_or_dying(hook, e) }
        {
            continue;
        }
        let at = unsafe { coords(hook, e) };
        let d = flat(at, p);
        if d > STREET_REACH || best.as_ref().is_some_and(|(nearest, _, _)| *nearest <= d) {
            continue;
        }
        let h = unsafe { heading(hook, e) };
        let walking = unsafe { gait_now(hook, e) }.0 > 0.5;
        let Some(under) = (unsafe { ground_z(hook, at) }) else { continue };
        // Back first for a walker, ahead first for one standing; then the sides.
        let ways: [[f32; 2]; 4] = if walking {
            [[0.0, -1.0], [0.0, 1.0], [1.0, 0.0], [-1.0, 0.0]]
        } else {
            [[0.0, 1.0], [0.0, -1.0], [1.0, 0.0], [-1.0, 0.0]]
        };
        for way in ways {
            let to = legs::offset_from(at, h, [way[0] * legs::TRIAL_REACH, way[1] * legs::TRIAL_REACH]);
            let flat_there = unsafe { ground_z(hook, to) }.is_some_and(|z| (z - under).abs() <= LEGS_FLAT);
            if flat_there && unsafe { probe(hook, at, to, e) }.is_none() {
                best = Some((d, e, [to[0], to[1], at[2]]));
                break;
            }
        }
    }
    best.map(|(_, e, to)| (e, to))
}

/// Gives trial `i` to the copies standing at `spots` (uid, ped, start, point)
/// and, for the last, to a pedestrian of the street; returns who is in it.
unsafe fn start_trial(
    hook: &Hook,
    trial: legs::Trial,
    spots: &[(String, Entity, [f32; 3], [f32; 3])],
    player: Entity,
    me: Option<([f32; 3], f32)>,
) -> Vec<Trialled> {
    let names = trial_names(trial);
    let mut peds = Vec::new();
    if trial == legs::Trial::Street {
        let Some((p, _)) = me else { return peds };
        let skip: Vec<Entity> = spots.iter().map(|(_, e, _, _)| *e).collect();
        let Some((ped, to)) = (unsafe { street_ped(hook, player, p, &skip) }) else {
            return peds;
        };
        let start = unsafe { coords(hook, ped) };
        unsafe { task_stride(hook, ped, to, 1.0, FOREVER) };
        let now = unsafe { status_of(hook, ped, names) };
        let state = unsafe { ped_state(hook, ped) };
        peds.push(Trialled {
            uid: String::new(),
            name: "the pedestrian",
            ped,
            tally: legs::Tally::new(start, Some(to), now),
        });
        legs_note(
            hook,
            &format!(
                "probe: the pedestrian is {:.1} m from you and is sent {:.0} m to {:.1},{:.1}: {state}",
                flat(start, p),
                legs::TRIAL_REACH,
                to[0],
                to[1]
            ),
        );
        return peds;
    }
    for (n, (uid, ped, start, point)) in spots.iter().enumerate() {
        let target = match trial {
            legs::Trial::Wander => None,
            legs::Trial::FollowPlayer => me.map(|(p, h)| legs::offset_from(p, h, FOLLOW_OFFSETS[n.min(1)])),
            _ => Some(*point),
        };
        unsafe {
            match trial {
                legs::Trial::Straight => task_stride(hook, *ped, *point, 1.0, walk_cells(1)),
                legs::Trial::ClearedStraight => {
                    clear_now(hook, *ped);
                    task_stride(hook, *ped, *point, 1.0, walk_cells(1));
                }
                legs::Trial::StraightForever => task_stride(hook, *ped, *point, 1.0, FOREVER),
                legs::Trial::AnyMeans => task_any_means(hook, *ped, *point, 1.0),
                legs::Trial::Wander => task_wander(hook, *ped),
                legs::Trial::FollowPlayer => {
                    let o = FOLLOW_OFFSETS[n.min(1)];
                    task_follow(hook, *ped, player, [o[0], o[1], 0.0], 1.0);
                }
                legs::Trial::Street => {}
            }
        }
        let now = unsafe { status_of(hook, *ped, names) };
        peds.push(Trialled {
            uid: uid.clone(),
            name: if is_far_copy(uid) { "the far copy" } else { "the near copy" },
            ped: *ped,
            tally: legs::Tally::new(*start, target, now),
        });
    }
    peds
}

/// Writes down what each ped did in trial `i`, and takes the order back: the
/// copies are put on their spots again, the pedestrian left to the street.
unsafe fn end_trial(
    hook: &Hook,
    (i, of, trial): (usize, usize, legs::Trial),
    peds: &mut Vec<Trialled>,
    spots: &[(String, Entity, [f32; 3], [f32; 3])],
    headings: &[(String, f32)],
) {
    if peds.is_empty() {
        let why = if trial == legs::Trial::Street {
            "no pedestrian of the street near enough, with flat, open ground beside it"
        } else {
            "no copy to give it to"
        };
        legs_note(hook, &format!("probe {} of {of} ({}): skipped, {why}", i + 1, trial.name()));
        return;
    }
    for one in peds.drain(..) {
        legs_note(
            hook,
            &format!(
                "probe {} of {of} ({}), {}: {}",
                i + 1,
                trial.name(),
                one.name,
                one.tally.describe()
            ),
        );
        unsafe {
            clear_tasks(hook, one.ped);
            if one.uid.is_empty() {
                continue;
            }
            if let Some((_, _, start, _)) = spots.iter().find(|(uid, _, _, _)| *uid == one.uid) {
                place(hook, one.ped, *start);
                if let Some((_, h)) = headings.iter().find(|(uid, _)| *uid == one.uid) {
                    set_heading(hook, one.ped, *h);
                }
            }
        }
    }
}

/// One frame of the probe: waits for the copies, gives each trial its turn,
/// samples what the engine reports every frame, and lets the tour begin when
/// the last trial is over (or when the copies never came).
unsafe fn probe_frame(
    hook: &Hook,
    test: &mut LegsTest,
    puppets: &HashMap<String, Puppet>,
    (player, me): (Entity, Option<([f32; 3], f32)>),
    trials: &'static [legs::Trial],
    now: Instant,
) {
    if test.line.is_none() || test.tour_from.is_some() {
        return;
    }
    if test.probe.laid != test.laid || test.probe.trials != trials {
        test.probe = Probe::new(test.laid, now, trials);
    }
    let copies = test.copies();
    let spots: Vec<(String, Entity, [f32; 3], [f32; 3])> = copies
        .iter()
        .filter_map(|(uid, start, _, point)| {
            let ped = puppets.get(uid).map(|puppet| puppet.entity).filter(Entity::valid)?;
            Some((uid.clone(), ped, *start, *point))
        })
        .collect();
    let headings: Vec<(String, f32)> = copies.iter().map(|(uid, _, h, _)| (uid.clone(), *h)).collect();
    let probe = &mut test.probe;
    let Some(began) = probe.began else {
        let waited = now.duration_since(probe.since);
        if probe.ready.is_none() && (spots.len() >= copies.len() || (!spots.is_empty() && waited >= PROBE_WAIT)) {
            probe.ready = Some(now);
        }
        if probe.ready.is_some_and(|ready| now.duration_since(ready) >= PROBE_SETTLE) {
            probe.began = Some(now);
            legs_note(
                hook,
                &format!(
                    "probe begins: {} orders, {:.0} s each, on {} cop{} standing still{}",
                    probe.trials.len(),
                    legs::TRIAL_SECONDS,
                    spots.len(),
                    if spots.len() == 1 { "y" } else { "ies" },
                    if spots.len() < copies.len() { " (the other never came)" } else { "" }
                ),
            );
            let group = unsafe { entity_of(hook, id::GET_PED_GROUP_INDEX, &player.cells()) };
            legs_note(
                hook,
                &format!(
                    "probe: your ped group (trainer bodyguards walk in it): {}",
                    if group.valid() { format!("0x{:X}:{:X}", group.a, group.b) } else { "none".to_string() }
                ),
            );
            for (uid, ped, _, _) in &spots {
                unsafe { keep_task(hook, *ped) };
                let state = unsafe { ped_state(hook, *ped) };
                legs_note(hook, &format!("probe: {} as made: {state}", if is_far_copy(uid) { "the far copy" } else { "the near copy" }));
            }
        } else if probe.ready.is_none() && waited >= PROBE_GIVE_UP {
            legs_note(hook, "probe: no copy came to give the orders to; the tour runs without it");
            probe.done = true;
            test.tour_from = Some(now);
        }
        return;
    };
    let of = probe.trials.len();
    let at = legs::trial_at(now.duration_since(began).as_secs_f32(), of);
    if probe.on != at.map(|(i, _)| i) {
        if let Some(i) = probe.on {
            unsafe { end_trial(hook, (i, of, probe.trials[i]), &mut probe.peds, &spots, &headings) };
        }
        probe.on = at.map(|(i, _)| i);
        probe.later = false;
        match at {
            Some((i, _)) => {
                probe.peds = unsafe { start_trial(hook, probe.trials[i], &spots, player, me) };
            }
            None => {
                legs_note(hook, "probe done: the tour begins");
                probe.done = true;
                test.tour_from = Some(now);
            }
        }
        return;
    }
    let Some((i, t)) = at else { return };
    let names = trial_names(probe.trials[i]);
    let later = !probe.later && t >= 1.0;
    probe.later |= later;
    for one in &mut probe.peds {
        if !unsafe { exists(hook, one.ped) } {
            continue;
        }
        let here = unsafe { coords(hook, one.ped) };
        let (speed, mbr, walk, run, sprint) = unsafe { gait_now(hook, one.ped) };
        one.tally.sample(here, speed, mbr, walk || run || sprint);
        if later {
            one.tally.status_later = Some(unsafe { status_of(hook, one.ped, names) });
        }
    }
}

/// Whether `uid` is the legs test's far copy, made of [`LEGS_STREET_MODEL`].
fn is_far_copy(uid: &str) -> bool {
    uid.starts_with("legs-test-") && uid.ends_with("-b")
}

/// The distance between two points on the ground, heights aside.
fn flat(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

/// The ground under `at`, from just above it: the first surface below (a
/// floor, a deck, the street), not a roof or a tree over it.
unsafe fn ground_z(hook: &Hook, at: [f32; 3]) -> Option<f32> {
    unsafe { ground_from(hook, at, at[2] + HEAD_ROOM) }
}

/// How far over a ped's position the ground under it is asked for from: over
/// its head, under the ceiling of a room.
const HEAD_ROOM: f32 = 1.5;
/// The height a trainer asks for the ground from (`groundZ`, the
/// call it checked in game): over everything, so the answer is the topmost
/// surface of the place.
const SKY: f32 = 1000.0;

/// The first surface under the point `from` metres up over `at`.  The cell is
/// handed over holding no number, so one the game says it filled and did not
/// is no ground either.
unsafe fn ground_from(hook: &Hook, at: [f32; 3], from: f32) -> Option<f32> {
    #[repr(C, align(16))]
    struct Cells([f32; 4]);
    let mut found = Cells([f32::NAN, 0.0, 0.0, 0.0]);
    let mut normal = Cells([0.0; 4]);
    let [xy, z] = pack([at[0], at[1], from]);
    let ok = unsafe {
        cell(
            hook,
            id::GET_GROUND_Z_AND_NORMAL_FOR_3D_COORD,
            &[xy, z, &mut found as *mut Cells as u64, &mut normal as *mut Cells as u64],
        )
    } & 0xFF
        != 0;
    (ok && found.0[0].is_finite()).then_some(found.0[0])
}

/// How far over the ground a peer at `at` is, as far as this game knows: `None`
/// where it has no ground (too far from the player for the street to be
/// there).  Asked from the sky first, as a trainer asks: with nothing over the
/// peer that is the ground under it.  Under a roof, a bridge or the ground
/// itself the floor is asked for from over the peer's head instead, a reading
/// used only once `checked` (see `legs::Gauge`); with something over a peer
/// and nothing under it there is no floor to walk on, which is as good as
/// the air.
unsafe fn over_ground(hook: &Hook, at: [f32; 3], checked: bool) -> Option<f32> {
    let top = unsafe { ground_from(hook, at, SKY) }?;
    if top <= at[2] + HEAD_ROOM {
        return Some(at[2] - top);
    }
    if !checked {
        return None;
    }
    Some(match unsafe { ground_z(hook, at) } {
        Some(floor) => at[2] - floor,
        None => f32::INFINITY,
    })
}

/// Whether `ped` stands or walks on the ground: on foot, and not in the air,
/// falling, jumping, climbing or lying in a ragdoll.
unsafe fn standing(hook: &Hook, ped: Entity) -> bool {
    let [a, b] = ped.cells();
    let yes = |native: u64| (unsafe { cell(hook, native, &[a, b]) }) & 0xFF != 0;
    yes(id::IS_PED_ON_FOOT)
        && !(yes(id::IS_ENTITY_IN_AIR)
            || yes(id::IS_PED_FALLING)
            || yes(id::IS_PED_JUMPING)
            || yes(id::IS_PED_RAGDOLL)
            || yes(id::IS_PED_CLIMBING))
}

/// Why `lines` are no place for the copies, if they are not: ground that is not
/// within [`LEGS_FLAT`] of the ground under the player at `p`, or something
/// across the way the copies would walk (a wall, a railing, a car), found with
/// the synchronous line probe was checked in game.  A probe that fails
/// finds nothing, so it can only miss a wall, never refuse open ground.
unsafe fn no_room(hook: &Hook, p: [f32; 3], lines: &[legs::Anchor], me: Entity) -> Option<String> {
    let Some(under) = (unsafe { ground_z(hook, p) }) else {
        return Some("no ground found under you".to_string());
    };
    for line in lines {
        let mut s = 0.0;
        while s <= legs::LINE + 0.01 {
            let (at, _) = line.pose(s, 1.0);
            match unsafe { ground_z(hook, at) } {
                None => return Some("no ground where the copies would walk".to_string()),
                Some(z) if (z - under).abs() > LEGS_FLAT => {
                    return Some(format!(
                        "the ground where the copies would walk is {:.1} m {} you",
                        (z - under).abs(),
                        if z < under { "below" } else { "above" }
                    ));
                }
                Some(_) => {}
            }
            s += LEGS_SAMPLE;
        }
    }
    for line in lines {
        let (from, _) = line.pose(0.0, 1.0);
        let (to, _) = line.pose(legs::LINE, 1.0);
        if unsafe { probe(hook, from, to, me) }.is_some() {
            return Some("something is in the copies' way (a wall, a railing, a car)".to_string());
        }
    }
    None
}

/// The legs test's own log, beside the settings: `ViceHook.log` starts over
/// whenever anything loads ViceHook again (a launcher's check after the game
/// closes does), so what the test measured is kept here as well.
static LEGS_LOG: OnceLock<PathBuf> = OnceLock::new();

/// A line for the legs test: in `ViceHook.log`, and appended to its own log.
fn legs_note(hook: &Hook, line: &str) {
    log_line(hook, line);
    let Some(path) = LEGS_LOG.get() else { return };
    let mut t = LocalTime::default();
    unsafe { GetLocalTime(&mut t) };
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        use std::io::Write;
        let _ = writeln!(
            file,
            "[{:02}:{:02}:{:02}.{:03}] {line}",
            t.hour, t.minute, t.second, t.millis
        );
    }
}

/// One frame of the legs test: lays the line when the player has stood still
/// away from it, puts the test double among `peers`, and says where the test
/// is.  `me` is the local player on foot (position, heading), when there is
/// one.  `None`: no line yet.
#[allow(clippy::too_many_arguments)]
fn legs_step(
    hook: &Hook,
    test: &mut LegsTest,
    ways: &[u8],
    me: Option<([f32; 3], f32)>,
    player: Entity,
    peers: &mut Vec<(String, Peer)>,
    now: Instant,
) -> Option<legs::Step> {
    if let Some((p, h)) = me {
        match test.rest {
            Some(rest) if flat(p, rest) <= 0.75 => {}
            was => {
                // A step is a little way on foot; further in one frame is the
                // game putting the player somewhere, which is not walking.
                if was.is_some_and(|rest| flat(p, rest) < 5.0) {
                    test.steps += 1;
                }
                test.rest = Some(p);
                test.rest_since = now;
            }
        }
        if now.duration_since(test.rest_since) < LEGS_REST {
            // Moving again: a refusal was for the spot just left.
            test.refused = None;
        }
        let away = test.line.as_ref().is_none_or(|line| flat(line.centre(), p) > LEGS_REACH);
        let waiting = test.refused.is_none();
        if away && waiting && test.steps >= LEGS_STEPS && now.duration_since(test.rest_since) >= LEGS_REST {
            let near = legs::Anchor::facing(p, h);
            let far = legs::Anchor::facing_at(p, h, legs::AHEAD + legs::FAR);
            if let Some(why) = unsafe { no_room(hook, p, &[near, far], player) } {
                // Not here: the copies stay where they were (if anywhere) and
                // the screen says why until the player moves on.
                legs_note(hook, &format!("legs test: not here: {why}"));
                test.refused = Some(why);
            } else {
                test.line = Some(near);
                test.far = Some(far);
                test.laid += 1;
                test.began = now;
                test.lap = None;
                // A new line, new copies: the probe runs again before the tour.
                test.probe = Probe::new(test.laid, now, test.probe.trials);
                test.tour_from = None;
                legs_note(
                    hook,
                    &format!(
                        "legs test: line {} laid {:.0} m in front of {:.1},{:.1},{:.1} (heading {:.2})",
                        test.laid,
                        legs::AHEAD,
                        p[0],
                        p[1],
                        p[2],
                        h
                    ),
                );
            }
        }
    }
    let line = test.line.as_ref()?;
    // Until the probe is over the copies stand on the tour's first packet,
    // at the ends of their lines; the tour's clock starts after it.
    let (elapsed, clock) = match test.tour_from {
        Some(from) => (now.duration_since(from).as_secs_f32(), from),
        None => (0.0, test.began),
    };
    let step = test.tour_from.map(|_| legs::tour(elapsed, ways));
    if let Some(step) = step
        && test.lap != Some(step.lap)
    {
        test.lap = Some(step.lap);
        legs_note(
            hook,
            &format!(
                "legs test: way {} of {} begins: gait={} ({})",
                step.way + 1,
                step.of,
                step.mode,
                legs::way_name(step.mode)
            ),
        );
    }
    let copies = [
        (test.uid(), "legs-test-near", Some(*line), false),
        (test.uid_far(), "legs-test-far", test.far, true),
    ];
    for (uid, name, anchor, mirror) in copies {
        let Some(anchor) = anchor else { continue };
        let (p, h, stamp) = anchor.packet_on(elapsed, mirror);
        peers.push((
            uid,
            Peer {
                name: name.to_string(),
                p,
                h,
                hp: 200,
                alive: true,
                seen: clock + Duration::from_secs_f32(stamp),
                vehicle: None,
                gun: Gun::default(),
                model: 0,
                pf: 0,
                plate: String::new(),
                veh_parts: Vec::new(),
                outfit: Vec::new(),
            },
        ));
    }
    step
}

/// What the legs test shows: the tour's way, or the probe's trial, and
/// whether there is a line, copies on it, or a refusal to say why not.
struct Banner<'a> {
    step: Option<legs::Step>,
    trial: Option<(usize, f32)>,
    trials: &'static [legs::Trial],
    laid: bool,
    drawn: bool,
    refused: Option<&'a str>,
}

/// What the legs test says on screen, under the status pill: which way (or
/// which of the probe's orders) is on and for how long, or what it is waiting
/// for.
unsafe fn legs_banner(hook: &Hook, banner: &Banner) {
    let Banner { step, trial, trials, laid, drawn, refused } = *banner;
    let width = 0.52;
    let left = (1.0 - width) * 0.5;
    let top = 0.056;
    let height = 0.088;
    let head = match (step, trial) {
        (Some(step), _) => format!(
            "LEGS TEST   way {} of {}: {}",
            step.way + 1,
            step.of,
            legs::way_name(step.mode)
        ),
        (None, Some((i, _))) => format!(
            "LEGS TEST   order {} of {}: {}",
            i + 1,
            trials.len(),
            trials.get(i).map_or("", |trial| trial.name())
        ),
        (None, None) => "LEGS TEST".to_string(),
    };
    let middle = match (step, trial) {
        _ if !laid => "walk a few steps onto flat, open ground, then stand still for 2 seconds".to_string(),
        _ if !drawn => {
            "the copies are not here yet (ViceLAN\\legs-test.log says why if they never come)".to_string()
        }
        (Some(step), _) => format!(
            "next way in {:.0} s   -   near copy: player model   -   far copy: bodyguard model",
            step.left.ceil()
        ),
        (None, Some((_, t))) => format!(
            "stand still: each copy gets one order - next in {:.0} s   -   then the walking starts",
            (legs::TRIAL_SECONDS - t).ceil().max(1.0)
        ),
        (None, None) => "getting the copies ready".to_string(),
    };
    let (foot, tint) = match refused {
        Some(why) => (format!("not here: {why} - try a flat, open spot"), ink::WARN),
        None if laid => (
            "to move the test: walk 12 m or more away, then stand still for 2 seconds".to_string(),
            ink::MUTED,
        ),
        None => (String::new(), ink::MUTED),
    };
    unsafe {
        rect(hook, left, top, width, height, ink::GLASS);
        rect(hook, left, top, 0.0032, height, ink::WARN);
        text(hook, &head, 0.5, top + 0.009, 0.0175, ink::TEXT, 1);
        text(hook, &middle, 0.5, top + 0.037, 0.0145, ink::DIM, 1);
        text(hook, &foot, 0.5, top + 0.061, 0.0140, tint, 1);
    }
}

/// How long a ped may make no progress before it is put where it should be.
const WALK_STUCK: Duration = Duration::from_millis(1600);
/// The same, for a car that is no longer on its way.
const DRIVE_RESYNC: f32 = 20.0;
const DRIVE_STEP: f32 = 6.0;
const DRIVE_COMMAND: Duration = Duration::from_millis(1000);
const DRIVE_STUCK: Duration = Duration::from_millis(3000);
/// The driver's seat of a vehicle.
const DRIVER_SEAT: i32 = -1;
/// The ped a replicated car is driven by: an ambient one, so a street full of
/// the host's traffic does not fill up with protagonists.
const DRIVER_MODEL: &str = "a_m_y_skater_01";

/// Where a puppet was last told to go, and how that is going.
#[derive(Debug, Clone, Copy)]
struct Walk {
    /// The position of the last task.
    to: [f32; 3],
    /// When that task was given.
    at: Instant,
    /// The smallest gap seen since: a gap that stops shrinking is a ped behind
    /// a wall, or a car against a kerb.
    gap: f32,
    /// When that gap last got smaller.
    since: Instant,
}

impl Walk {
    fn new(p: [f32; 3], now: Instant) -> Walk {
        Walk { to: p, at: now, gap: f32::MAX, since: now }
    }

    /// A new start: the progress tracker begins again from here.
    fn commanded(&mut self, to: [f32; 3], gap: f32, now: Instant) {
        self.to = to;
        self.at = now;
        self.gap = gap;
        self.since = now;
    }
}

/// Walks a ped towards `to`, or puts it there when walking cannot close the gap.
unsafe fn walk_to(
    hook: &Hook,
    ped: Entity,
    to: [f32; 3],
    h: f32,
    walk: &mut Walk,
    speed: f32,
    tight: bool,
    now: Instant,
) {
    let here = unsafe { coords(hook, ped) };
    let gap = apart(here, to);
    let resync = if tight { 4.5 } else { WALK_RESYNC };
    let stuck_limit = if tight { Duration::from_millis(600) } else { WALK_STUCK };
    let stuck = gap > 2.0 && now.duration_since(walk.since) > stuck_limit;
    if gap > resync || stuck {
        unsafe {
            place(hook, ped, to);
            set_heading(hook, ped, h);
        }
        walk.commanded(to, gap, now);
        return;
    }
    if gap + 0.25 < walk.gap {
        walk.gap = gap;
        walk.since = now;
    }
    // Close enough to be standing in it: only the facing is left to copy.
    if gap < 1.0 {
        unsafe { set_heading(hook, ped, h) };
        return;
    }
    if apart(walk.to, to) > WALK_STEP && now.duration_since(walk.at) > WALK_COMMAND {
        unsafe { task_walk(hook, ped, to, speed) };
        // A moving target never makes the gap shrink: without this the "no
        // progress" check teleported a running player every WALK_STUCK.
        walk.commanded(to, gap, now);
    }
}

/// Seats a driver in a replicated car when the host reports one present, using
/// the host driver's actual model when streamed; removes the driver when empty.
/// Returns `true` if a spawn task was launched this pass.
unsafe fn seat_driver(
    hook: &Hook,
    stream: &mut Stream,
    spawner: &mut create::Spawner,
    remote: &mut Remote,
    cfg: &Config,
    allow_spawn: bool,
    now: Instant,
) -> bool {
    if remote.seen.fl & entities::FL_HAS_DRIVER == 0 {
        if let Some(driver) = remote.driver.take() {
            unsafe { delete(hook, driver) };
        }
        return false;
    }
    if !allow_spawn || !cfg.drivers || remote.driver.is_some() || now < remote.driver_retry {
        return false;
    }
    remote.driver_retry = now + Duration::from_secs(3);
    let fallback = model::key_of(DRIVER_MODEL).unwrap_or(0);
    let key = if remote.seen.dm != 0 && unsafe { stream.ready(hook, remote.seen.dm, now) } {
        remote.seen.dm
    } else if fallback != 0 && unsafe { stream.ready(hook, fallback, now) } {
        fallback
    } else {
        return false;
    };
    match spawner.ped(hook, key, remote.seen.p, remote.seen.h) {
        Ok(ped) => {
            unsafe {
                show_ped(hook, ped);
                give_body(hook, ped);
                give_gait(hook, ped);
                sit_in(hook, ped, remote.entity, DRIVER_SEAT);
            }
            remote.driver = Some(ped);
            log_line(hook, &format!("driver seated in 0x{key:016X}"));
        }
        Err(why) => spawn_note(hook, &format!("driver 0x{key:016X}: {why}")),
    }
    true
}

/// Frame-by-frame smooth velocity/rotation interpolation for mission vehicles
/// and unmanned vehicles so chase cars never rely on drifting traffic AI.
unsafe fn interpolate_remote_vehicle(hook: &Hook, remote: &mut Remote, dt: f32, now: Instant) {
    let car = remote.entity;
    let ahead = now.duration_since(remote.seen_at).as_secs_f32().min(RIDE_LOOK);
    let k = (dt * RIDE_EASE).min(1.0);
    let before = remote.p;
    let before_h = remote.h;
    let before_rot = remote.rot;
    for i in 0..3 {
        let goal = remote.to[i] + remote.vel[i] * ahead;
        remote.p[i] += (goal - remote.p[i]) * k;
    }
    remote.h = (remote.h + shortest_angle(remote.to_h - remote.h) * k)
        .rem_euclid(std::f32::consts::TAU);
    let has_rot = remote.to_rot != [0.0; 3];
    if has_rot {
        for i in 0..3 {
            remote.rot[i] = lerp_deg(remote.rot[i], remote.to_rot[i], k);
        }
    }
    let moved = apart(before, remote.p) > 0.001
        || shortest_angle(remote.h - before_h).abs() > 0.001
        || (has_rot
            && (remote.rot[0] - before_rot[0]).abs()
                + (remote.rot[1] - before_rot[1]).abs()
                + (remote.rot[2] - before_rot[2]).abs()
                > 0.05);
    if moved {
        unsafe {
            carry(hook, car, remote.p, remote.vel);
            if has_rot {
                set_entity_rot(hook, car, remote.rot);
            } else {
                set_heading(hook, car, remote.h);
            }
        }
    }
}

/// Drives, or carries, one of the host's cars: the driver follows the packets
/// until the two worlds have drifted further than a car can make up.
unsafe fn drive_to(hook: &Hook, remote: &mut Remote, dt: f32, now: Instant, fresh: bool) {
    let car = remote.entity;
    let Some(driver) = remote.driver else {
        unsafe { interpolate_remote_vehicle(hook, remote, dt, now) };
        return;
    };
    // A driver keeps the car on its way between two packets: there is nothing
    // to do until one arrives, and re-tasking it here is what made it stutter.
    if !fresh {
        return;
    }
    let here = unsafe { coords(hook, car) };
    let gap = apart(here, remote.seen.p);
    let stuck = gap > 6.0 && now.duration_since(remote.walk.since) > DRIVE_STUCK;
    if gap > DRIVE_RESYNC || stuck {
        unsafe {
            place(hook, car, remote.seen.p);
            set_heading(hook, car, remote.seen.h);
        }
        remote.walk.commanded(remote.seen.p, gap, now);
        return;
    }
    if gap + 0.5 < remote.walk.gap {
        remote.walk.gap = gap;
        remote.walk.since = now;
    }
    if apart(remote.walk.to, remote.seen.p) > DRIVE_STEP
        && now.duration_since(remote.walk.at) > DRIVE_COMMAND
    {
        unsafe { task_drive(hook, driver, car, remote.seen.p, remote.speed) };
        // Same as for a walker: a moving car's gap does not shrink either.
        remote.walk.commanded(remote.seen.p, gap, now);
    }
}

/// How hard a peer's car is pulled onto the packets' position each second, and
/// how far ahead of the last packet the car is aimed.  The pull is near-total
/// and the aim is short, so the car is drawn where the packets put it, between
/// two of them, instead of four times a second.
const RIDE_EASE: f32 = 16.0;
const RIDE_LOOK: f32 = 0.25;

/// A peer in a car: makes the car once, sits the puppet in it, and drives the
/// car to where the packets say -- aimed at where it is going, not where it
/// was, so four packets a second do not read as four jumps.
#[allow(clippy::too_many_arguments)]
unsafe fn ride_along(
    hook: &Hook,
    stream: &mut Stream,
    spawner: &mut create::Spawner,
    puppet: &mut Puppet,
    ride: Ride,
    plate: &str,
    veh_parts: &[u32],
    dt: f32,
    now: Instant,
) -> bool {
    // FALSE while the car's model is not in memory: the caller then draws the
    // player on foot, because a double left frozen beside a car that never
    // streamed is worse than one walking where the packets put them.
    if puppet.ride_model != 0 && puppet.ride_model != ride.m {
        // Another car: the old one is not this player's any more.
        if let Some(car) = puppet.ride.take() {
            unsafe { delete(hook, car) };
        }
    }
    puppet.ride_model = ride.m;
    // The game forgets what it streams out: a car that is gone is made again.
    if let Some(car) = puppet.ride
        && !unsafe { exists(hook, car) }
    {
        puppet.ride = None;
    }
    if puppet.ride.is_none() {
        let mut model = ride.m;
        if !unsafe { stream.ready(hook, model, now) } {
            if stream.waited(model, now) < CAR_PATIENCE {
                spawn_note(
                    hook,
                    &format!(
                        "peer's car 0x{:016X} is not streamed: drawing the player on foot",
                        ride.m
                    ),
                );
                return false;
            }
            // The car never came: a car of the mod's own, so the player is in
            // one and not walking beside it.
            model = FALLBACK_CAR;
            if !unsafe { stream.ready(hook, model, now) } {
                return false;
            }
            spawn_note(
                hook,
                &format!("peer's car 0x{:016X} will not stream: using 0x{FALLBACK_CAR:016X}", ride.m),
            );
        }
        match spawner.vehicle(hook, model, ride.p, ride.h) {
            Ok(car) => {
                unsafe {
                    if !plate.is_empty() {
                        set_vehicle_plate(hook, car, plate);
                    }
                    show_ped(hook, car);
                    give_body(hook, car);
                    start_engine(hook, car);
                    sit_in(hook, puppet.entity, car, DRIVER_SEAT);
                    if ride.sr {
                        set_siren(hook, car, true);
                    }
                    if ride.eh < 950 {
                        set_engine_health(hook, car, f32::from(ride.eh));
                    }
                    apply_tyre_mask(hook, car, ride.ty, 0);
                    apply_door_masks(hook, car, ride.dr, ride.db, 0, 0);
                }
                puppet.ride = Some(car);
                puppet.p = ride.p;
                puppet.h = ride.h;
                puppet.to = ride.p;
                puppet.to_h = ride.h;
                puppet.rot = ride.rot;
                puppet.to_rot = ride.rot;
                puppet.siren = ride.sr;
                puppet.engine_hp = ride.eh;
                puppet.tyres = ride.ty;
                puppet.doors_open = ride.dr;
                puppet.doors_broken = ride.db;
                puppet.parts_applied.clear();
                puppet.parts_at = now;
                puppet.seen_at = now;
                puppet.vel = [0.0; 3];
                log_line(hook, &format!("peer's car 0x{:016X}", ride.m));
            }
            Err(why) => {
                spawn_note(hook, &format!("peer's car 0x{:016X}: {why}", ride.m));
                return false;
            }
        }
        return puppet.ride.is_some();
    }
    let Some(car) = puppet.ride else { return false };
    if ride.p != puppet.to || ride.h != puppet.to_h || ride.rot != puppet.to_rot {
        // A new packet: where it went, over how long, is how fast it goes.
        let took = now.duration_since(puppet.seen_at).as_secs_f32().max(1.0e-3);
        for i in 0..3 {
            puppet.vel[i] = ((ride.p[i] - puppet.to[i]) / took).clamp(-60.0, 60.0);
        }
        puppet.to = ride.p;
        puppet.to_h = ride.h;
        puppet.to_rot = ride.rot;
        puppet.seen_at = now;
    }
    if ride.sr != puppet.siren {
        unsafe { set_siren(hook, car, ride.sr) };
        puppet.siren = ride.sr;
    }
    if (ride.eh - puppet.engine_hp).abs() >= 25 || (ride.eh < 400 && ride.eh != puppet.engine_hp) {
        unsafe { set_engine_health(hook, car, f32::from(ride.eh)) };
        puppet.engine_hp = ride.eh;
    }
    if ride.ty != puppet.tyres {
        unsafe { apply_tyre_mask(hook, car, ride.ty, puppet.tyres) };
        puppet.tyres = ride.ty;
    }
    if ride.dr != puppet.doors_open || ride.db != puppet.doors_broken {
        unsafe { apply_door_masks(hook, car, ride.dr, ride.db, puppet.doors_open, puppet.doors_broken) };
        puppet.doors_open = ride.dr;
        puppet.doors_broken = ride.db;
    }
    if !veh_parts.is_empty() && now >= puppet.parts_at {
        puppet.parts_at = now + Duration::from_millis(250);
        unsafe { apply_vehicle_parts(hook, car, veh_parts, &mut puppet.parts_applied, 4) };
    }
    let ahead = now.duration_since(puppet.seen_at).as_secs_f32().min(RIDE_LOOK);
    let k = (dt * RIDE_EASE).min(1.0);
    let before = puppet.p;
    let before_h = puppet.h;
    let before_rot = puppet.rot;
    for i in 0..3 {
        let goal = puppet.to[i] + puppet.vel[i] * ahead;
        puppet.p[i] += (goal - puppet.p[i]) * k;
    }
    puppet.h = (puppet.h + shortest_angle(puppet.to_h - puppet.h) * k)
        .rem_euclid(std::f32::consts::TAU);
    let has_rot = puppet.to_rot != [0.0; 3];
    if has_rot {
        for i in 0..3 {
            puppet.rot[i] = lerp_deg(puppet.rot[i], puppet.to_rot[i], k);
        }
    }
    unsafe {
        let moved = apart(before, puppet.p) > 0.001
            || shortest_angle(puppet.h - before_h).abs() > 0.001
            || (has_rot
                && (puppet.rot[0] - before_rot[0]).abs()
                    + (puppet.rot[1] - before_rot[1]).abs()
                    + (puppet.rot[2] - before_rot[2]).abs()
                    > 0.05);
        if moved {
            carry(hook, car, puppet.p, puppet.vel);
            if has_rot {
                set_entity_rot(hook, car, puppet.rot);
            } else {
                set_heading(hook, car, puppet.h);
            }
        }
        // A crash can throw the driver out; put it back now and then, or the car
        // drives on with nobody in it.
        if now >= puppet.seat_at {
            puppet.seat_at = now + Duration::from_millis(500);
            if !riding(hook, puppet.entity) {
                sit_in(hook, puppet.entity, car, DRIVER_SEAT);
            }
        }
    }
    true
}

/// How long a peer's own character gets to stream in before the double is made
/// of the mod's configured model instead.
const MODEL_PATIENCE: Duration = Duration::from_secs(12);

/// A remote player drawn in this world.
struct Puppet {
    entity: Entity,
    /// The character the peer said it was when this double was decided on, and
    /// when the double was first wanted: a model that never streams in is
    /// given up on for the mod's own after a while.
    want: u64,
    born: Instant,
    p: [f32; 3],
    h: f32,
    retry: Instant,
    /// The weapon this puppet has been given, and when to try again if the
    /// game would not take it.
    gun: u32,
    gun_at: Instant,
    /// The two packets the puppet is drawn between.
    glide: Glide,
    /// The walk this double is on, when `gait` asks for one.
    stride: Option<Stride>,
    /// How fast the peer is going and on which gait, read off every packet it
    /// sends, and the packet last read.
    pacer: Pacer,
    heard: Instant,
    /// The way of giving it legs (`gait`) that was last applied.
    mode: u8,
    /// When what the engine says the double is doing is next written down.
    note_at: Instant,
    /// The car this player is sitting in, when one was made for it.
    ride: Option<Entity>,
    /// The model that car was made of, so a different car replaces it.
    ride_model: u64,
    /// Where the last packet put the car, which way, and when it arrived: the
    /// gap between two packets is what says how fast it is going.
    to: [f32; 3],
    to_h: f32,
    seen_at: Instant,
    vel: [f32; 3],
    rot: [f32; 3],
    to_rot: [f32; 3],
    siren: bool,
    engine_hp: i16,
    dead: bool,
    /// The last packet's position and heading on foot, so a packet that repeats
    /// the previous one costs no native call at all.
    last_p: [f32; 3],
    last_h: f32,
    /// When the puppet's entity is checked to still exist.
    checked: Instant,
    /// When the ped riding in a car is checked to still be in it.
    seat_at: Instant,
    /// The hidden guide it follows (`gait=8`, `9`, `10`), and when to try
    /// making one again if the game would not.
    guide: Option<Guide>,
    guide_retry: Instant,
    /// Which way the automatic way (`gait=11`) has this double on.
    auto: legs::Auto,
    /// The extra velocity this frame's push gave it (`gait=12`, `13`).
    pushed: Option<[f32; 2]>,
    /// Whether its peer is off the ground (see `legs::Aloft`) and when that
    /// is next looked at; since when the log's lines about it are counted,
    /// how many it has had since, and how many changes it was not told of.
    aloft: legs::Aloft,
    aloft_at: Instant,
    aloft_said: Instant,
    aloft_lines: u8,
    aloft_unsaid: u32,
    /// Map marker id attached to this peer (e.g. host indicator on clients).
    blip: i32,
    /// True when hidden on the host because all vehicle seats were occupied by story NPCs.
    hidden_passenger: bool,
    tyres: u8,
    doors_open: u8,
    doors_broken: u8,
    parts_applied: Vec<u32>,
    parts_at: Instant,
    outfit_applied: Vec<[u8; 12]>,
    outfit_failed: Vec<[u8; 12]>,
    outfit_at: Instant,
    duck_at: Instant,
    reload_at: Instant,
    was_reload: bool,
    downed: bool,
}

/// A puppet drawn for one of the host's own peds or vehicles: what it looked
/// like in the last packet, and where it is drawn.
struct Remote {
    entity: Entity,
    p: [f32; 3],
    h: f32,
    to: [f32; 3],
    to_h: f32,
    vel: [f32; 3],
    seen_at: Instant,
    rot: [f32; 3],
    to_rot: [f32; 3],
    seen: entities::Seen,
    retry: Instant,
    /// The weapon this copy has been given, when to try again, and the health
    /// of the host's own ped that was last put on it.
    gun: u32,
    gun_at: Instant,
    hp: i32,
    /// The walk or drive task in flight.
    walk: Walk,
    /// The ped seated in a replicated car, when one was made.
    driver: Option<Entity>,
    /// When to try seating a driver again.
    driver_retry: Instant,
    /// How fast the last packet says it was going, in metres per second.
    speed: f32,
    /// Whether a packet has changed this copy since it was last moved: the
    /// engine animates what it drives and walks, so a packet that repeats
    /// itself leaves the entity alone.
    fresh: bool,
    /// When the entity is looked at even without a new packet.
    next_check: Instant,
    /// Mission objective map marker id attached to this replicated entity.
    blip: i32,
    dead: bool,
    exploded: bool,
    siren: bool,
    engine_hp: i16,
    on_fire: bool,
    last_shot: Instant,
    tyres: u8,
    doors_open: u8,
    doors_broken: u8,
}

/// Takes a client's copy of one of the host's entities away: the car and the
/// ped sitting in it.
unsafe fn retire(hook: &Hook, remote: &mut Remote) {
    unsafe {
        remove_marker(hook, remote.blip);
        delete(hook, remote.entity);
        if let Some(driver) = remote.driver.take() {
            delete(hook, driver);
        }
    }
    remote.blip = 0;
    remote.entity = Entity::default();
}

/// The models the puppets need in memory, asked for once a second until the
/// game reports them streamed in.
#[derive(Default)]
struct Stream {
    loaded: HashMap<u64, bool>,
    asked: HashMap<u64, Instant>,
    first: HashMap<u64, Instant>,
}

/// A car every build streams in (a spawn that loaded on both PCs):
/// what a peer's car is drawn as when its own model will not come.
const FALLBACK_CAR: u64 = 0xEAAF_21F3_8026_627D;
/// How long a peer's own car gets to stream in before the fallback is used.
const CAR_PATIENCE: Duration = Duration::from_secs(6);

impl Stream {
    /// How long `key` has been asked for without arriving.
    fn waited(&self, key: u64, now: Instant) -> Duration {
        self.first.get(&key).map(|at| now.saturating_duration_since(*at)).unwrap_or_default()
    }

    /// Whether `key` is in memory, asking for it when it is not.
    unsafe fn ready(&mut self, hook: &Hook, key: u64, now: Instant) -> bool {
        if key == 0 {
            return false;
        }
        if self.loaded.get(&key).copied().unwrap_or(false) {
            return true;
        }
        self.first.entry(key).or_insert(now);
        let ask = self.asked.entry(key).or_insert(now);
        if now >= *ask {
            *ask = now + Duration::from_secs(1);
            unsafe { call(hook, id::REQUEST_MODEL, &[key, 0]) };
        }
        let loaded = unsafe { cell(hook, id::HAS_MODEL_LOADED, &[key]) } & 0xFF != 0;
        if loaded {
            self.loaded.insert(key, true);
        }
        loaded
    }
}

/// Why the host's neighbourhood stops being copied.
const HEARD_EVERY: Duration = Duration::from_secs(4);

/// The peds and vehicles of the lobby's world.  The host reads what is around
/// it and sends it; a client drops its own and rebuilds the host's.
struct Neighbourhood {
    tracker: entities::Tracker,
    puppets: HashMap<usize, Remote>,
    stream: Stream,
    /// When the host last said what it has.
    heard: Option<Instant>,
    /// Arrival time of the last host packet already applied to the tracker.
    last_packet: Option<Instant>,
    /// When we last read our own neighbourhood.
    next_read: Instant,
    /// A client: when its own street is next swept; what the sweeps took and
    /// which population types they saw since the log last said so, when that
    /// was, and what it said.
    next_sweep: Instant,
    taken: usize,
    kinds: u16,
    noted: Instant,
    swept: String,
    /// The cars the local player has driven, newest last: the player's own,
    /// which no sweep takes.
    mine: Vec<Entity>,
    /// The check of the game's reading of the ground just under a ped (see
    /// `legs::Gauge`), and when the local player's ground is next read for it.
    gauge: legs::Gauge,
    gauge_at: Instant,
}

impl Neighbourhood {
    fn new() -> Neighbourhood {
        Neighbourhood {
            tracker: entities::Tracker::new(),
            puppets: HashMap::new(),
            stream: Stream::default(),
            heard: None,
            last_packet: None,
            next_read: Instant::now(),
            next_sweep: Instant::now(),
            taken: 0,
            kinds: 0,
            noted: Instant::now(),
            swept: String::new(),
            mine: Vec::new(),
            gauge: legs::Gauge::new(),
            gauge_at: Instant::now(),
        }
    }

    /// The host's half: what is around us, for the clients.
    unsafe fn publish(&mut self, hook: &Hook, shared: &Shared, ped: Entity, cfg: &Config, now: Instant, skip: &[Entity]) {
        if !cfg.entities || now < self.next_read {
            return;
        }
        let status = shared.status();
        let hz = if cfg.story_coop
            && (status.story_in_mission || shared.local_has_mission_entities())
        {
            cfg.ent_hz.clamp(1, 15).max(12)
        } else {
            cfg.ent_hz.clamp(1, 15)
        };
        self.next_read = now + Duration::from_millis(1000 / hz as u64);
        if status.role != "host" || !ped.valid() {
            shared.set_local_remotes(None);
            return;
        }
        let list = unsafe { nearby(hook, ped, cfg, skip) };
        // One line, and only when the count changes: whether the host's own
        // street is being read at all is the first thing to look at in the log.
        let peds = list.iter().filter(|s| s.k == entities::PED).count();
        let objs = list.iter().filter(|s| s.k == entities::OBJECT).count();
        ent_line(
            hook,
            &format!(
                "entities: the host has {} ({} peds, {} cars, {} objs)",
                list.len(),
                peds,
                list.len() - peds - objs,
                objs
            ),
        );
        shared.set_local_remotes(Some(list));
    }

    /// A client's own street, swept of the game's random peds and traffic
    /// while the host's is coming in (see [`sweep_city`]).
    unsafe fn sweep(&mut self, hook: &Hook, cfg: &Config, ped: Entity, made: &[Entity], now: Instant) {
        // A car the player has driven is the player's, in it or out of it,
        // in a lobby or before one: a stolen car is still the street's by its
        // population type, and would go the moment the player stepped out.
        if ped.valid()
            && let Some(car) = unsafe { vehicle_in(hook, ped) }
            && !self.mine.contains(&car)
        {
            self.mine.push(car);
            if self.mine.len() > MINE_MOST {
                self.mine.remove(0);
            }
        }
        let hearing = self.heard.map(|at| now.duration_since(at) < HEARD_EVERY).unwrap_or(false);
        if !cfg.entities || cfg.local_population || !hearing || now < self.next_sweep {
            return;
        }
        self.next_sweep = now + SWEEP_EVERY;
        self.mine.retain(|car| unsafe { exists(hook, *car) });
        // Only where the host's street is drawn in its place.
        let spots: Vec<[f32; 3]> = self.puppets.values().map(|remote| remote.seen.p).collect();
        let Some(street) = host_street(&spots) else {
            return;
        };
        // The host's street as drawn here is ours to keep too.
        let mut keep: Vec<Entity> = made.to_vec();
        keep.extend(self.mine.iter().copied());
        for remote in self.puppets.values() {
            keep.push(remote.entity);
            keep.extend(remote.driver);
        }
        let (taken, census) =
            unsafe { sweep_city(hook, ped, cfg.ent_radius.clamp(20.0, 300.0), &keep, street) };
        self.taken += taken;
        for (kind, n) in census.iter().enumerate() {
            if *n > 0 {
                self.kinds |= 1 << kind;
            }
        }
        // One line every ten seconds, and only when it says something new.
        if now.saturating_duration_since(self.noted) >= SWEEP_NOTE {
            let kinds: Vec<String> = (0..9).filter(|kind| self.kinds & (1 << kind) != 0).map(|kind| kind.to_string()).collect();
            let line = format!(
                "entities: own street, where the host's is drawn: {} of the game's own taken off in {} s; population types around the player: {}",
                self.taken,
                SWEEP_NOTE.as_secs(),
                if kinds.is_empty() { "none".to_string() } else { kinds.join(" ") }
            );
            if self.swept != line {
                log_line(hook, &line);
                self.swept = line;
            }
            self.taken = 0;
            self.kinds = 0;
            self.noted = now;
        }
    }

    /// The client's half: the host's peds and vehicles, spawned and moved.
    unsafe fn follow(
        &mut self,
        hook: &Hook,
        spawner: &mut create::Spawner,
        shared: &Shared,
        cfg: &Config,
        dt: f32,
        now: Instant,
    ) {
        if !cfg.entities {
            return;
        }
        // The client's own city goes quiet only while the host's world is
        // actually coming in: alone, or with the host gone, it is its own again.
        let hearing = self.heard.map(|at| now.duration_since(at) < HEARD_EVERY).unwrap_or(false);
        if !cfg.local_population && hearing {
            unsafe { quiet_city(hook) };
        }
        match shared.remotes_stamped() {
            Some((list, stamp)) => {
                self.heard = Some(now);
                // `remotes()` returns the same list every frame: stepping the
                // tracker on it each frame marked every entity "fresh" each
                // frame, read every speed as 0 and counted misses in frames.
                // Step once per host packet.
                let fresh_packet = self.last_packet != Some(stamp);
                let packet_gap = self
                    .last_packet
                    .map(|at| stamp.saturating_duration_since(at).as_secs_f32())
                    .unwrap_or(0.0)
                    .clamp(0.05, 1.0);
                self.last_packet = Some(stamp);
                let drawing = self.puppets.values().filter(|r| r.entity.valid()).count();
                ent_line(
                    hook,
                    &format!(
                        "entities: got {} from the host, {} drawn",
                        list.len(),
                        drawing
                    ),
                );
                let changes = if fresh_packet { self.tracker.step(&list) } else { Vec::new() };
                for change in changes {
                    match change {
                        entities::Change::Born(at) => {
                            let Some(slot) = self.tracker.slot(at) else { continue };
                            self.puppets.insert(
                                at,
                                Remote {
                                    entity: Entity::default(),
                                    p: slot.seen.p,
                                    h: slot.seen.h,
                                    to: slot.seen.p,
                                    to_h: slot.seen.h,
                                    vel: [0.0; 3],
                                    seen_at: now,
                                    rot: slot.seen.rot,
                                    to_rot: slot.seen.rot,
                                    seen: slot.seen,
                                    retry: now,
                                    gun: 0,
                                    gun_at: now,
                                    hp: 0,
                                    walk: Walk::new(slot.seen.p, now),
                                    driver: None,
                                    driver_retry: now,
                                    speed: 1.0,
                                    fresh: true,
                                    next_check: now,
                                    blip: 0,
                                    dead: false,
                                    exploded: false,
                                    siren: false,
                                    engine_hp: 1000,
                                    on_fire: false,
                                    last_shot: now,
                                    tyres: slot.seen.ty,
                                    doors_open: slot.seen.dr,
                                    doors_broken: slot.seen.db,
                                },
                            );
                        }
                        entities::Change::Moved(at) => {
                            let Some(slot) = self.tracker.slot(at) else { continue };
                            if let Some(remote) = self.puppets.get_mut(&at) {
                                // How fast the host's world has it going, from
                                // the distance between two packets.
                                let gone = apart(remote.seen.p, slot.seen.p);
                                remote.speed = (gone / packet_gap).clamp(1.0, 30.0);
                                for i in 0..3 {
                                    remote.vel[i] = ((slot.seen.p[i] - remote.to[i]) / packet_gap).clamp(-60.0, 60.0);
                                }
                                remote.to = slot.seen.p;
                                remote.to_h = slot.seen.h;
                                remote.to_rot = slot.seen.rot;
                                remote.seen_at = now;
                                remote.seen = slot.seen;
                                remote.fresh = true;
                            }
                        }
                        entities::Change::Died(at) => {
                            if let Some(mut remote) = self.puppets.remove(&at) {
                                unsafe { retire(hook, &mut remote) };
                            }
                        }
                    }
                }
            }
            None => {
                // The host went quiet: take its traffic away rather than leave
                // it standing in our world.
                let stale = self.heard.map(|at| now.duration_since(at) > HEARD_EVERY).unwrap_or(false);
                if stale {
                    self.heard = None;
                    for change in self.tracker.clear() {
                        if let entities::Change::Died(at) = change
                            && let Some(mut remote) = self.puppets.remove(&at)
                        {
                            unsafe { retire(hook, &mut remote) };
                        }
                    }
                }
            }
        }
        // The two halves of this need different fields of `self`, and so does
        // the spawner: borrow them apart instead of through `self`.
        let stream = &mut self.stream;
        let puppets = &mut self.puppets;
        // One weapon given per pass: a give waits on the game for a few frames,
        // and a street of armed peds must not hold the fiber for seconds.
        let mut arming = 0u32;
        let mut spawns = 0u32;
        let mut driver_spawns = 0u32;
        let mission_waiting = puppets
            .values()
            .any(|r| !r.entity.valid() && r.seen.ms && now >= r.retry);
        for remote in puppets.values_mut() {
            if !remote.entity.valid() {
                if now < remote.retry {
                    continue;
                }
                if spawns >= 2 || (mission_waiting && !remote.seen.ms) {
                    continue;
                }
                remote.retry = now + Duration::from_secs(2);
                let model = remote.seen.model();
                if !unsafe { stream.ready(hook, model, now) } {
                    continue;
                }
                spawns += 1;
                let made = if remote.seen.k == entities::OBJECT {
                    match hook.spawn_object {
                        Some(spawn_obj) => {
                            let mut obj = Entity::default();
                            if unsafe { spawn_obj(model, Vec3::at(remote.seen.p), &mut obj) } != 0 && obj.valid() {
                                Ok(obj)
                            } else {
                                Err("spawnObject failed".into())
                            }
                        }
                        None => Err("spawnObject unavailable".into()),
                    }
                } else if remote.seen.k == entities::VEHICLE {
                    spawner.vehicle(hook, model, remote.seen.p, remote.seen.h)
                } else {
                    spawner.ped(hook, model, remote.seen.p, remote.seen.h)
                };
                match made {
                    Ok(entity) => {
                        unsafe {
                            show_ped(hook, entity);
                            if remote.seen.k == entities::OBJECT {
                                if remote.seen.rot != [0.0; 3] {
                                    set_entity_rot(hook, entity, remote.seen.rot);
                                } else {
                                    set_heading(hook, entity, remote.seen.h);
                                }
                                remote.dead = false;
                                remote.exploded = false;
                            } else if remote.seen.k == entities::VEHICLE {
                                give_body(hook, entity);
                                start_engine(hook, entity);
                                if remote.seen.fl & entities::FL_SIREN != 0 {
                                    set_siren(hook, entity, true);
                                    remote.siren = true;
                                }
                                if remote.seen.eh < 950 {
                                    set_engine_health(hook, entity, f32::from(remote.seen.eh));
                                }
                                remote.engine_hp = remote.seen.eh;
                                if remote.seen.rot != [0.0; 3] {
                                    set_entity_rot(hook, entity, remote.seen.rot);
                                }
                                apply_tyre_mask(hook, entity, remote.seen.ty, 0);
                                apply_door_masks(hook, entity, remote.seen.dr, remote.seen.db, 0, 0);
                                remote.tyres = remote.seen.ty;
                                remote.doors_open = remote.seen.dr;
                                remote.doors_broken = remote.seen.db;
                                remote.exploded = false;
                            } else {
                                give_body(hook, entity);
                                give_gait(hook, entity);
                                // A copy of the host's ped is meant to be hurt
                                // and to fall where the host's does.
                                damageable(hook, entity);
                                if remote.seen.fl & entities::FL_DEAD != 0 {
                                    set_health(hook, entity, 0);
                                    remote.hp = 0;
                                    remote.dead = true;
                                } else if remote.seen.hp > 0 {
                                    set_health(hook, entity, remote.seen.hp);
                                    remote.hp = remote.seen.hp;
                                    remote.dead = false;
                                } else {
                                    remote.dead = false;
                                }
                            }
                        }
                        remote.entity = entity;
                        remote.driver = None;
                        remote.p = remote.seen.p;
                        remote.h = remote.seen.h;
                        remote.to = remote.seen.p;
                        remote.to_h = remote.seen.h;
                        remote.vel = [0.0; 3];
                        remote.rot = remote.seen.rot;
                        remote.to_rot = remote.seen.rot;
                        remote.seen_at = now;
                        remote.on_fire = false;
                        remote.walk = Walk::new(remote.seen.p, now);
                        remote.fresh = true;
                        remote.next_check = now;
                        if cfg.story_coop && remote.seen.k != entities::OBJECT && remote.seen.ms && !remote.dead && !remote.exploded {
                            let colour = if remote.seen.k == entities::VEHICLE {
                                VH_MARKER_COLOUR_YELLOW
                            } else if remote.seen.hd == entities::DISP_HOSTILE {
                                VH_MARKER_COLOUR_RED
                            } else {
                                VH_MARKER_COLOUR_GREEN
                            };
                            remote.blip = unsafe { attach_marker(hook, entity, VH_MARKER_OBJECTIVE, colour) };
                        }
                    }
                    Err(why) => spawn_note(hook, &format!("entity 0x{model:016X}: {why}")),
                }
                continue;
            }
            // Frame-by-frame smooth velocity/rotation interpolation for mission
            // vehicles and driverless vehicles so chases match the host closely.
            if remote.seen.k == entities::VEHICLE
                && !remote.exploded
                && (remote.seen.ms || remote.seen.fl & entities::FL_HAS_DRIVER == 0)
            {
                unsafe { interpolate_remote_vehicle(hook, remote, dt, now) };
            }
            // A packet is the only thing worth a native call: between two of
            // them the engine animates what it drives and walks, so touching the
            // entity every frame only cost the fiber its rate.
            let fresh = std::mem::take(&mut remote.fresh);
            if !fresh && now < remote.next_check {
                continue;
            }
            remote.next_check = now + Duration::from_millis(500);
            if !unsafe { exists(hook, remote.entity) } {
                unsafe { remove_marker(hook, remote.blip) };
                remote.blip = 0;
                remote.entity = Entity::default();
                remote.driver = None;
                continue;
            }
            if remote.seen.k == entities::OBJECT {
                let moved = apart(remote.p, remote.seen.p) > 0.05;
                let turned = (remote.rot[0] - remote.seen.rot[0]).abs()
                    + (remote.rot[1] - remote.seen.rot[1]).abs()
                    + (remote.rot[2] - remote.seen.rot[2]).abs()
                    > 1.0;
                if moved {
                    unsafe { place(hook, remote.entity, remote.seen.p) };
                    remote.p = remote.seen.p;
                }
                if turned {
                    unsafe { set_entity_rot(hook, remote.entity, remote.seen.rot) };
                    remote.rot = remote.seen.rot;
                }
                continue;
            }
            let gone_dead = remote.dead || remote.exploded;
            if cfg.story_coop && remote.seen.ms && !gone_dead && remote.blip == 0 {
                let colour = if remote.seen.k == entities::VEHICLE {
                    VH_MARKER_COLOUR_YELLOW
                } else if remote.seen.hd == entities::DISP_HOSTILE {
                    VH_MARKER_COLOUR_RED
                } else {
                    VH_MARKER_COLOUR_GREEN
                };
                remote.blip = unsafe { attach_marker(hook, remote.entity, VH_MARKER_OBJECTIVE, colour) };
            } else if (!cfg.story_coop || !remote.seen.ms || gone_dead) && remote.blip != 0 {
                unsafe { remove_marker(hook, remote.blip) };
                remote.blip = 0;
            }
            let want_fire = remote.seen.fl & entities::FL_ON_FIRE != 0;
            if want_fire != remote.on_fire {
                unsafe { set_fire(hook, remote.entity, want_fire) };
                remote.on_fire = want_fire;
            }
            if remote.seen.k == entities::VEHICLE {
                let want_siren = remote.seen.fl & entities::FL_SIREN != 0;
                if want_siren != remote.siren {
                    unsafe { set_siren(hook, remote.entity, want_siren) };
                    remote.siren = want_siren;
                }
                if !remote.exploded
                    && ((remote.seen.eh - remote.engine_hp).abs() >= 25
                        || (remote.seen.eh < 400 && remote.seen.eh != remote.engine_hp))
                {
                    unsafe { set_engine_health(hook, remote.entity, f32::from(remote.seen.eh)) };
                    remote.engine_hp = remote.seen.eh;
                }
                if remote.seen.ty != remote.tyres {
                    unsafe { apply_tyre_mask(hook, remote.entity, remote.seen.ty, remote.tyres) };
                    remote.tyres = remote.seen.ty;
                }
                if remote.seen.dr != remote.doors_open || remote.seen.db != remote.doors_broken {
                    unsafe {
                        apply_door_masks(
                            hook,
                            remote.entity,
                            remote.seen.dr,
                            remote.seen.db,
                            remote.doors_open,
                            remote.doors_broken,
                        );
                    }
                    remote.doors_open = remote.seen.dr;
                    remote.doors_broken = remote.seen.db;
                }
                if remote.seen.fl & entities::FL_DEAD != 0 && !remote.exploded {
                    remote.exploded = true;
                    unsafe {
                        set_engine_health(hook, remote.entity, -100.0);
                        if has_native(hook, id::EXPLODE_VEHICLE) {
                            let [va, vb] = remote.entity.cells();
                            call(hook, id::EXPLODE_VEHICLE, &[va, vb, 1, 0, 0, 0]);
                        }
                        remove_marker(hook, remote.blip);
                    }
                    remote.blip = 0;
                }
                if unsafe { seat_driver(hook, stream, spawner, remote, cfg, driver_spawns < 1, now) } {
                    driver_spawns += 1;
                }
                // Mission and unmanned vehicles are interpolated smoothly above;
                // ambient driven vehicles keep AI driving.
                if !remote.seen.ms && remote.seen.fl & entities::FL_HAS_DRIVER != 0 {
                    unsafe { drive_to(hook, remote, dt, now, fresh) };
                }
            } else {
                // Ped death sync: catch FL_DEAD or hp dropping to 0.
                let is_now_dead = remote.seen.fl & entities::FL_DEAD != 0
                    || (remote.seen.hp == 0 && remote.hp > 0);
                if is_now_dead && !remote.dead {
                    remote.dead = true;
                    remote.hp = 0;
                    unsafe {
                        damageable(hook, remote.entity);
                        set_health(hook, remote.entity, 0);
                        if has_native(hook, id::APPLY_DAMAGE_TO_PED) {
                            let [ta, tb] = remote.entity.cells();
                            call(hook, id::APPLY_DAMAGE_TO_PED, &[ta, tb, 500, 1, 0, 0, 1, 0]);
                        }
                        remove_marker(hook, remote.blip);
                    }
                    remote.blip = 0;
                    continue;
                }
                if remote.dead {
                    continue;
                }
                // What the host's ped has left, and what it is carrying: the
                // health is what makes a body fall here too, the weapon is
                // what is pointed at the street.
                if remote.seen.hp > 0 && remote.seen.hp != remote.hp {
                    remote.hp = remote.seen.hp;
                    unsafe { set_health(hook, remote.entity, remote.hp) };
                }
                if remote.seen.w != remote.gun && arming < 1 && now >= remote.gun_at {
                    arming += 1;
                    remote.gun_at = now + Duration::from_secs(6);
                    if unsafe { arm_puppet(hook, spawner, remote.entity, remote.seen.w) } {
                        remote.gun = remote.seen.w;
                    }
                }
                if remote.seen.fl & entities::FL_SHOOTING != 0
                    && remote.gun != 0
                    && now >= remote.last_shot + Duration::from_millis(120)
                {
                    remote.last_shot = now;
                    let at = unsafe { coords(hook, remote.entity) };
                    let f = unsafe { forward(hook, remote.entity) };
                    let origin = [at[0] + f[0] * 0.6, at[1] + f[1] * 0.6, at[2] + 1.15];
                    let end = [origin[0] + f[0] * 45.0, origin[1] + f[1] * 45.0, origin[2] + f[2] * 45.0];
                    unsafe { shoot_bullet(hook, Shot::new(remote.gun, origin, end, 0), remote.entity) };
                }
                if fresh {
                    unsafe {
                        walk_to(
                            hook,
                            remote.entity,
                            remote.seen.p,
                            remote.seen.h,
                            &mut remote.walk,
                            remote.speed,
                            remote.seen.ms,
                            now,
                        )
                    };
                }
            }
        }
    }
}

/// The models the peers are drawn with: the configured one first, so a server
/// keeps the look it was given, then the game's protagonist (Jason or Lucia)
/// and an ambient ped, so a name the game never loads still leaves something on
/// screen.
/// The models a puppet may be made of, in the order they are tried: the
/// configured one, then two ambient pedestrians taken from known spawns
/// (so the build has them), then the protagonist, so a typo in `settings.ini`
/// still leaves the other players something to see.
fn model_names(configured: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in [
        configured,
        "player_story000_00",
        "g_m_m_guardia_00",
        "a_m_y_beach_01",
    ] {
        if model::key_of(name).is_ok() && !names.iter().any(|n: &String| n == name) {
            names.push(name.to_string());
        }
    }
    names
}

fn model_candidates(configured: &str) -> Vec<u64> {
    model_names(configured)
        .iter()
        .filter_map(|name| model::key_of(name).ok())
        .collect()
}

/// The ped model, asked for once a second until the game reports it streamed
/// in. A name the game never loads is dropped for the next candidate, so a
/// typo in `settings.ini` does not leave the lobby pedless.
/// How long one model gets to stream in before the next candidate is tried: a
/// story character's model is heavy, so this is generous.
const WAIT_FOR_MODEL: Duration = Duration::from_secs(20);

struct Models {
    keys: Vec<u64>,
    names: Vec<String>,
    at: usize,
    ready: bool,
    next_request: Instant,
    next_switch: Instant,
}

impl Models {
    fn new(keys: Vec<u64>, names: Vec<String>, now: Instant) -> Models {
        Models {
            keys,
            names,
            at: 0,
            ready: false,
            next_request: now,
            next_switch: now + WAIT_FOR_MODEL,
        }
    }

    fn key(&self) -> u64 {
        self.keys.get(self.at).copied().unwrap_or(0)
    }

    /// The name of the candidate at `at`, for the log.
    fn name(&self) -> &str {
        self.names.get(self.at).map(String::as_str).unwrap_or("?")
    }

    fn ready(&self) -> bool {
        self.ready
    }

    /// TRUE once the model is streamed in; a note when that changes.
    unsafe fn poll(&mut self, hook: &Hook, now: Instant) -> Option<String> {
        if self.ready || self.keys.is_empty() {
            return None;
        }
        let key = self.key();
        if now >= self.next_request {
            self.next_request = now + Duration::from_secs(1);
            unsafe { call(hook, id::REQUEST_MODEL, &[key, 0]) };
        }
        let loaded = unsafe { cell(hook, id::HAS_MODEL_LOADED, &[key]) } & 0xFF != 0;
        if loaded {
            self.ready = true;
            return Some(format!("ped model {} (0x{key:016X}) ready", self.name()));
        }
        if now >= self.next_switch && self.at + 1 < self.keys.len() {
            let missed = self.name().to_string();
            self.at += 1;
            self.next_switch = now + WAIT_FOR_MODEL;
            self.next_request = now;
            return Some(format!(
                "model {missed} (0x{key:016X}) did not load; trying {} (0x{:016X})",
                self.name(),
                self.key()
            ));
        }
        None
    }

    /// Moves on to the next candidate after the game refused what we made of
    /// this one; a note when it did.
    fn refused(&mut self, now: Instant) -> Option<String> {
        if self.at + 1 >= self.keys.len() {
            return None;
        }
        let refused = self.key();
        let refused_name = self.name().to_string();
        self.at += 1;
        self.ready = false;
        self.next_request = now;
        self.next_switch = now + WAIT_FOR_MODEL;
        Some(format!(
            "model {refused_name} (0x{refused:016X}) was refused; trying {} (0x{:016X})",
            self.name(),
            self.key()
        ))
    }
}

/// One line per distinct state of the copied world, not one a second: the log
/// says how much the host hands out and how much arrives.
static LAST_ENT: Mutex<String> = Mutex::new(String::new());

fn ent_line(hook: &Hook, note: &str) {
    if let Ok(mut last) = LAST_ENT.lock() {
        if *last == note {
            return;
        }
        *last = note.to_string();
    }
    log_line(hook, note);
}

/// One line per distinct spawn failure, not one every retry.
fn spawn_note(hook: &Hook, note: &str) {
    if let Ok(mut last) = LAST_SPAWN.lock() {
        if *last == note {
            return;
        }
        *last = note.to_string();
    }
    log_line(hook, &format!("no ped: {note}"));
}

/// Called from `DllMain`: leaves the loader lock at once and sets the mod up
/// on a thread of its own.
pub fn start(module: Module) {
    // A raw handle is not `Send`; the integer is, and it is the same value.
    let handle = module as usize;
    let _ = std::thread::Builder::new()
        .name("vicelan-boot".into())
        .spawn(move || unsafe { boot(handle as Module) });
}

/// Called from `DllMain` on unload: stop the fiber before the code goes away.
pub fn stop(module: Module) {
    STOP_MEDIA.store(true, Ordering::Relaxed);
    HOST_STREAM_MODE.store(StreamMode::Off as u8, Ordering::Relaxed);
    if let Some(hook) = HOOK.get() {
        if let Some(unregister) = hook.script_unregister {
            unsafe { unregister(module) };
        }
    }
}

unsafe fn boot(module: Module) {
    let Some(hook) = (unsafe { Hook::resolve() }) else { return };
    if HOOK.set(hook).is_err() {
        return;
    }
    let hook = HOOK.get().expect("set above");
    let cfg = load_config(module);
    HUD.store(cfg.hud, Ordering::Relaxed);
    HUD_KEY.store(crate::config::key_code(&cfg.hud_key), Ordering::Relaxed);
    LIST_KEY.store(crate::config::key_code(&cfg.players_key), Ordering::Relaxed);
    CUTSCENE_KEY.store(crate::config::key_code(&cfg.cutscene_key), Ordering::Relaxed);
    RALLY_KEY.store(crate::config::key_code(&cfg.rally_key), Ordering::Relaxed);
    PING_KEY.store(crate::config::key_code(&cfg.ping_key), Ordering::Relaxed);
    let _ = CONFIG.set(cfg.clone());

    log_line(hook, &format!("ViceLAN {}: menu on {}", crate::VERSION, cfg.menu_key.to_ascii_uppercase()));
    log_line(
        hook,
        &format!(
            "settings: session={} mode={} sync_hz={} model={}",
            cfg.enabled,
            cfg.mode.as_str(),
            cfg.sync_hz,
            cfg.ped_model
        ),
    );
    log_line(
        hook,
        &format!(
            "story: coop={} cutscenes={} dialogue={} quality={} stream_port={}",
            cfg.story_coop,
            cfg.stream_cutscenes,
            cfg.stream_dialogue_audio,
            cfg.stream_quality.as_str(),
            cfg.effective_stream_port()
        ),
    );
    log_line(hook, &format!("legs: gait={} legs_test={}", cfg.gait, cfg.legs_test));
    if cfg.legs_test != 0
        && let Some(settings) = config_file(module)
        && let Some(folder) = settings.parent()
    {
        let _ = LEGS_LOG.set(folder.join("legs-test.log"));
        let mut t = LocalTime::default();
        unsafe { GetLocalTime(&mut t) };
        legs_note(
            hook,
            &format!(
                "---- legs test, {}-{:02}-{:02}: ViceLAN {}, gait={} legs_test={}",
                t.year,
                t.month,
                t.day,
                crate::VERSION,
                cfg.gait,
                cfg.legs_test
            ),
        );
    }

    let shared = Arc::new(Shared::new());
    shared.update(|s| s.enabled = cfg.enabled);
    let _ = SHARED.set(Arc::clone(&shared));

    let log: net::Log = Arc::new(move |line: &str| {
        if let Some(hook) = HOOK.get() {
            log_line(hook, line);
        }
    });

    // The settings file is re-read while the game runs: the menu writes it,
    // and a hand edit counts too.
    let live = Arc::new(match config_file(module) {
        Some(settings) => Live::new(settings, cfg.clone()),
        // No folder to read or write: the settings stay the ones from startup.
        None => Live::new(PathBuf::new(), cfg.clone()),
    });
    let _ = LIVE.set(Arc::clone(&live));
    let watched = Arc::clone(&live);
    let _ = std::thread::Builder::new().name("vicelan-live".into()).spawn(move || loop {
        watched.reload();
        std::thread::sleep(Duration::from_millis(1000));
    });

    let (ns, nl, nlog) = (Arc::clone(&shared), Arc::clone(&live), Arc::clone(&log));
    let _ = std::thread::Builder::new()
        .name("vicelan-net".into())
        .spawn(move || net::run(ns, nl, nlog));

    let (hs, hl, hlog) = (Arc::clone(&shared), Arc::clone(&live), Arc::clone(&log));
    let _ = std::thread::Builder::new()
        .name("vicelan-media-host".into())
        .spawn(move || media_host_thread(hs, hl, hlog));

    let (cs, cl, clog) = (Arc::clone(&shared), Arc::clone(&live), Arc::clone(&log));
    let _ = std::thread::Builder::new()
        .name("vicelan-media-client".into())
        .spawn(move || media_client_thread(cs, cl, clog));

    if let Some(register) = hook.keyboard_register {
        unsafe { register(on_key) };
    }
    unsafe { (hook.script_register)(module, script_main) };
}

fn log_line(hook: &Hook, line: &str) {
    if let Some(log) = hook.log {
        if let Ok(text) = CString::new(line.replace('\0', "")) {
            unsafe { log(text.as_ptr() as *const u8) };
        }
    }
}

/// Whether the player list's key is down right now.  Asked of the system once
/// a frame rather than through ViceHook's keyboard handler: the list has to go
/// away the moment the key is let go, and a release is exactly what a handler
/// that only reports key-downs never tells us.
fn list_held() -> bool {
    let key = LIST_KEY.load(Ordering::Relaxed);
    key != 0 && (unsafe { GetAsyncKeyState(key as i32) } as u16) & 0x8000 != 0
}

/// Every key goes to the menu's queue ([`crate::input`]); `hud_key` (F3) shows
/// and hides the status line; `cutscene_key` (End) toggles manual cutscene
/// streaming (host); `rally_key` (F12) rallies to the host / boards the host's
/// car (client); `ping_key` (B) places a tactical world ping.
unsafe extern "system" fn on_key(key: u32, _repeats: u16, scan: u8, _extended: i32, _alt: i32, was_down: i32, up_now: i32) {
    crate::input::on_key(key, scan, up_now == 0);
    if was_down != 0 || up_now == 0 {
        return;
    }
    let hud_vk = HUD_KEY.load(Ordering::Relaxed);
    if hud_vk != 0 && key == hud_vk {
        HUD.fetch_xor(true, Ordering::Relaxed);
    } else if let Some(shared) = SHARED.get() {
        let cutscene_vk = CUTSCENE_KEY.load(Ordering::Relaxed);
        let rally_vk = RALLY_KEY.load(Ordering::Relaxed);
        let ping_vk = PING_KEY.load(Ordering::Relaxed);
        if cutscene_vk != 0 && key == cutscene_vk {
            let status = shared.status();
            if status.enabled && status.role == "host" {
                let on = shared.toggle_manual_cutscene();
                shared.update(|s| {
                    s.note = if on {
                        "Story Co-op: manual cutscene stream ON".into()
                    } else {
                        "Story Co-op: manual cutscene stream OFF".into()
                    };
                });
            }
        } else if rally_vk != 0 && key == rally_vk {
            let status = shared.status();
            if status.enabled && status.role == "client" {
                shared.request_rally();
            }
        } else if ping_vk != 0 && key == ping_vk && !crate::input::capturing() {
            let status = shared.status();
            if status.enabled && status.connected {
                shared.request_ping();
            }
        }
    }
}

/// How often a lobby's log says what the mod's own pass costs.
const LOAD_EVERY: Duration = Duration::from_secs(10);

/// What the mod's own pass costs the game: how many passes a second, how long
/// one takes and the longest of them.  A stutter that is the mod's shows here;
/// one that is the game's own (or the emulator's) does not.
struct Load {
    since: Instant,
    passes: u32,
    total: Duration,
    worst: Duration,
}

impl Load {
    fn new(now: Instant) -> Load {
        Load { since: now, passes: 0, total: Duration::ZERO, worst: Duration::ZERO }
    }

    /// Counts one pass that took `spent`; every [`LOAD_EVERY`] it returns the
    /// line for the log and starts over.
    fn add(&mut self, spent: Duration, now: Instant) -> Option<String> {
        self.passes += 1;
        self.total += spent;
        self.worst = self.worst.max(spent);
        let over = now.saturating_duration_since(self.since);
        if over < LOAD_EVERY {
            return None;
        }
        let line = format!(
            "load: {:.0} passes a second, {:.2} ms each, the longest {:.1} ms",
            self.passes as f32 / over.as_secs_f32(),
            self.total.as_secs_f32() * 1000.0 / self.passes as f32,
            self.worst.as_secs_f32() * 1000.0
        );
        *self = Load::new(now);
        Some(line)
    }
}

/// The script fiber: never returns, gives the frame back every pass.
unsafe extern "system" fn script_main() {
    let Some(hook) = HOOK.get() else { return };
    let Some(shared) = SHARED.get() else { return };
    let mut cfg = CONFIG.get().cloned().unwrap_or_default();
    let mut menu = Menu::new();
    let mut linger = false;
    let mut pad_menu = PadMenuState::new();
    let started = Instant::now();
    let mut next_settings = Instant::now();
    let mut models = Models::new(
        model_candidates(&cfg.ped_model),
        model_names(&cfg.ped_model),
        Instant::now(),
    );
    let mut spawner = create::Spawner::new();
    log_line(
        hook,
        &format!("remote peds: {} (0x{:016X})", cfg.ped_model, models.key()),
    );

    let mut puppets: HashMap<String, Puppet> = HashMap::new();
    let mut applied = Applied::new();
    let mut neighbourhood = Neighbourhood::new();
    let mut combat = Gunplay::new();
    let mut legs_test = LegsTest::new(Instant::now());
    let mut story_rt = StoryRuntime::new();
    let mut load = Load::new(Instant::now());
    let mut last = Instant::now();
    loop {
        let now = Instant::now();
        let dt = now.duration_since(last).as_secs_f32().min(0.25);
        last = now;
        unsafe {
            tick(
                hook,
                shared,
                &cfg,
                &mut models,
                &mut spawner,
                &mut puppets,
                &mut applied,
                &mut neighbourhood,
                &mut combat,
                &mut legs_test,
                &mut story_rt,
                dt,
                now,
            )
        };
        unsafe { menu_frame(hook, shared, &mut menu, &mut linger, &mut pad_menu, started, now) };
        // What the menu's Options change reaches the pass within a second.
        if now >= next_settings {
            next_settings = now + Duration::from_secs(1);
            if let Some(live) = LIVE.get() {
                cfg = live.config();
                HUD_KEY.store(crate::config::key_code(&cfg.hud_key), Ordering::Relaxed);
                CUTSCENE_KEY.store(crate::config::key_code(&cfg.cutscene_key), Ordering::Relaxed);
                RALLY_KEY.store(crate::config::key_code(&cfg.rally_key), Ordering::Relaxed);
                PING_KEY.store(crate::config::key_code(&cfg.ping_key), Ordering::Relaxed);
            }
        }
        // Said only in a lobby: alone there is nothing of ours to weigh.
        if let Some(line) = load.add(now.elapsed(), Instant::now())
            && shared.status().connected
        {
            log_line(hook, &line);
        }
        unsafe { (hook.script_wait)(0) };
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn tick(
    hook: &Hook,
    shared: &Shared,
    cfg: &Config,
    models: &mut Models,
    spawner: &mut create::Spawner,
    puppets: &mut HashMap<String, Puppet>,
    applied: &mut Applied,
    neighbourhood: &mut Neighbourhood,
    combat: &mut Gunplay,
    legs_test: &mut LegsTest,
    story_rt: &mut StoryRuntime,
    dt: f32,
    now: Instant,
) {
    // The local player, which only we are authoritative on.
    let ped = unsafe { entity_of(hook, id::PLAYER_PED_ID, &[]) };
    let status = shared.status();
    let is_client = status.connected && status.role == "client";
    let is_host = status.connected && status.role == "host";
    let mut gun = Gun::default();
    // The same player, when alive and on foot: who the legs test is laid for.
    let mut on_foot = None;
    let host_uid = shared.host_uid();
    let host_car: Option<Entity> = if is_client && cfg.story_coop {
        host_uid.as_deref().and_then(|u| puppets.get(u)).and_then(|p| p.ride)
    } else {
        None
    };
    if ped.valid() {
        let p = unsafe { coords(hook, ped) };
        let h = unsafe { heading(hook, ped) };
        let hp = unsafe { health(hook, ped) };
        let dead = unsafe { dead_or_dying(hook, ped) };
        // A player in a car owns that car too: if a client is sitting inside
        // the host's vehicle, report passenger mode (`rd = true`) instead of
        // spawning a duplicate car on the host.
        let mut vehicle = unsafe { ride_of(hook, ped) };
        if is_client
            && cfg.story_coop
            && let Some(hcar) = host_car
            && let Some(my_car) = unsafe { vehicle_in(hook, ped) }
            && my_car == hcar
            && let Some(mut ride) = vehicle
        {
            ride = Ride::passenger(ride.m, ride.p, ride.h, ride.st.max(0), ride.mp);
            vehicle = Some(ride);
            if !neighbourhood.mine.contains(&hcar) {
                neighbourhood.mine.push(hcar);
                if neighbourhood.mine.len() > MINE_MOST {
                    neighbourhood.mine.remove(0);
                }
            }
        }
        gun = unsafe { gun_of(hook, ped) };
        let model = unsafe { cell(hook, id::GET_ENTITY_MODEL, &ped.cells()) };
        unsafe { story_rt.poll_local_meta(hook, ped, now) };
        let mut pf = unsafe { read_posture_flags(hook, ped) };
        if story_rt.downed.is_downed() {
            pf |= PF_DOWNED;
        }
        if vehicle.is_none() && !dead {
            on_foot = Some((p, h));
        }
        shared.set_local(Some(Local {
            p,
            h,
            hp,
            alive: !dead && hp > 0,
            at: now,
            vehicle,
            gun,
            model,
            pf,
            plate: story_rt.local_plate.clone(),
            veh_parts: story_rt.local_veh_parts.clone(),
            outfit: story_rt.local_outfit.clone(),
        }));
        // What this game has: the host sends it, the clients copy it.
        shared.set_local_world(Some(unsafe { world_of(hook, ped) }));
    } else {
        shared.set_local(None);
        shared.set_local_world(None);
    }
    unsafe { follow(hook, shared, cfg, ped, applied, now) };
    // The local player's round, co-op damage hits on the host, and other players' rounds.
    if ped.valid() {
        unsafe { combat.fire(hook, shared, ped, gun, &neighbourhood.puppets, cfg, now) };
        if is_host && cfg.story_coop {
            unsafe { apply_coop_hits(hook, shared, ped) };
        }
    }
    // The puppets this mod drew are ours, not the world's to read back.
    let made: Vec<Entity> = puppets
        .values()
        .flat_map(|puppet| {
            [
                puppet.entity,
                puppet.ride.unwrap_or_default(),
                puppet.guide.as_ref().map(|guide| guide.ped).unwrap_or_default(),
            ]
        })
        .collect();
    // The world's peds and vehicles: ours out when we are the host, the host's
    // in when we are a client.
    unsafe { neighbourhood.publish(hook, shared, ped, cfg, now, &made) };
    unsafe { neighbourhood.follow(hook, spawner, shared, cfg, dt, now) };
    unsafe { neighbourhood.sweep(hook, cfg, ped, &made, now) };

    if let Some(note) = unsafe { models.poll(hook, now) } {
        log_line(hook, &note);
    }
    let ready = models.ready();
    // The reading of the ground just under a ped is tried on the local player,
    // who stands on it, before it says anything of another (`legs::Gauge`).
    if cfg.in_air
        && !puppets.is_empty()
        && !neighbourhood.gauge.trusted()
        && now >= neighbourhood.gauge_at
        && let Some((p, _)) = on_foot
    {
        neighbourhood.gauge_at = now + GAUGE_EVERY;
        if unsafe { standing(hook, ped) }
            && let Some(line) = neighbourhood.gauge.sample(p[2], unsafe { ground_z(hook, p) })
        {
            // And what the same place reads asked from the sky, the way a
            // player in the open is looked at: for whoever reads the log.
            let sky = match unsafe { ground_from(hook, p, SKY) } {
                Some(top) => format!("the topmost surface is {:.2} m under you", p[2] - top),
                None => "nothing is found".to_string(),
            };
            log_line(hook, &format!("{line}; asked from the sky, {sky}"));
        }
    }

    let mut peers = shared.peers();
    // How the doubles are given legs: what the settings say, or, in the legs
    // test, whichever way the test is on -- with a double of its own to watch.
    let mut mode = cfg.gait;
    let mut legs_at = None;
    if cfg.legs_test != 0 {
        legs_at = legs_step(hook, legs_test, legs::ways(cfg.legs_test), on_foot, ped, &mut peers, now);
        if let Some(step) = legs_at {
            mode = step.mode;
        }
    }
    // Until its probe is over, the legs test's copies are the probe's.
    let probing = cfg.legs_test != 0 && legs_test.line.is_some() && legs_test.tour_from.is_none();
    for (uid, peer) in &peers {
        let puppet = puppets.entry(uid.clone()).or_insert(Puppet {
            entity: Entity::default(),
            want: peer.model,
            born: now,
            p: peer.p,
            h: peer.h,
            retry: now,
            gun: 0,
            gun_at: now,
            glide: Glide::new(peer.p, peer.h, now),
            stride: None,
            pacer: Pacer::new(),
            heard: peer.seen,
            mode,
            note_at: now,
            ride: None,
            ride_model: 0,
            to: peer.p,
            to_h: peer.h,
            seen_at: now,
            vel: [0.0; 3],
            rot: [0.0; 3],
            to_rot: [0.0; 3],
            siren: false,
            engine_hp: 1000,
            dead: false,
            last_p: peer.p,
            last_h: peer.h,
            checked: now,
            seat_at: now,
            guide: None,
            guide_retry: now,
            auto: legs::Auto::new(AUTO_RUNG.load(Ordering::Relaxed)),
            pushed: None,
            aloft: legs::Aloft::new(),
            aloft_at: now,
            aloft_said: now,
            aloft_lines: 0,
            aloft_unsaid: 0,
            blip: 0,
            hidden_passenger: false,
            tyres: 0,
            doors_open: 0,
            doors_broken: 0,
            parts_applied: Vec::new(),
            parts_at: now,
            outfit_applied: Vec::new(),
            outfit_failed: Vec::new(),
            outfit_at: now,
            duck_at: now,
            reload_at: now,
            was_reload: false,
            downed: false,
        });
        if !puppet.entity.valid() {
            unsafe { remove_marker(hook, puppet.blip) };
            puppet.blip = 0;
            // A guide outlives no double: a new one gets a new guide.
            unsafe { drop_guide(hook, puppet.entity, puppet.guide.take()) };
            // The legs test's far copy is made of a street model of its own;
            // every other double of the model remote players are drawn with.
            let far_copy = is_far_copy(uid);
            let (key, streamed) = if far_copy {
                let key = model::key_of(LEGS_STREET_MODEL).unwrap_or(0);
                (key, unsafe { neighbourhood.stream.ready(hook, key, now) })
            } else if peer.model != 0 && now.duration_since(puppet.born) < MODEL_PATIENCE {
                // The character the peer plays, once it has streamed in.
                (peer.model, unsafe { neighbourhood.stream.ready(hook, peer.model, now) })
            } else {
                (models.key(), ready)
            };
            if streamed && now >= puppet.retry {
                puppet.retry = now + Duration::from_secs(3);
                match spawner.ped(hook, key, peer.p, peer.h) {
                    Ok(entity) => {
                        unsafe {
                            show_ped(hook, entity);
                            give_body(hook, entity);
                            give_gait(hook, entity);
                        }
                        puppet.entity = entity;
                        puppet.want = peer.model;
                        puppet.p = peer.p;
                        puppet.h = peer.h;
                        puppet.glide = Glide::new(peer.p, peer.h, now);
                        puppet.stride = None;
                        puppet.outfit_applied.clear();
                        puppet.outfit_failed.clear();
                        let line = format!(
                            "remote ped for {} (0x{:016X}) at {:.1},{:.1},{:.1}",
                            peer.name, key, peer.p[0], peer.p[1], peer.p[2]
                        );
                        if uid.starts_with("legs-test-") {
                            legs_note(hook, &line);
                        } else {
                            log_line(hook, &line);
                        }
                    }
                    Err(why) => {
                        if uid.starts_with("legs-test-") {
                            legs_note(hook, &format!("no ped for {}: {why}", peer.name));
                        }
                        spawn_note(hook, &format!("ped for {}: {why}", peer.name));
                        // The far copy's model is not the one other players
                        // are drawn with: its refusal says nothing about that.
                        if !far_copy
                            && let Some(note) = models.refused(now)
                        {
                            log_line(hook, &note);
                        }
                    }
                }
            }
            continue;
        }
        // The peer changed character (or told us which one at last): the double
        // is made again as that one.
        if peer.model != 0 && peer.model != puppet.want && !is_far_copy(uid) {
            puppet.want = peer.model;
            puppet.born = now;
            unsafe { delete(hook, puppet.entity) };
            puppet.entity = Entity::default();
            puppet.outfit_applied.clear();
            puppet.outfit_failed.clear();
            puppet.retry = now;
            continue;
        }
        // One packet is one thing to copy: between two of them the puppet walks,
        // or the car drives, on its own, so nothing is touched.
        let fresh = puppet.last_p != peer.p || puppet.last_h != peer.h;
        if fresh {
            puppet.last_p = peer.p;
            puppet.last_h = peer.h;
            // A new position starts a new segment: the one being walked is over
            // here, and the frame sits at the head of the next.
            puppet.glide.packet(peer.p, peer.h, now);
        }
        if fresh || now >= puppet.checked {
            puppet.checked = now + Duration::from_millis(1000);
            if !unsafe { exists(hook, puppet.entity) } {
                if let Some(car) = puppet.ride.take() {
                    unsafe { delete(hook, car) };
                }
                unsafe { drop_guide(hook, Entity::default(), puppet.guide.take()) };
                puppet.entity = Entity::default();
                continue;
            }
        }
        if probing && uid.starts_with("legs-test-") {
            // The probe gives the copies their orders, and nothing else moves
            // them until it is over.
            continue;
        }
        // Peer death and resurrection sync so downed friends visibly drop and recover.
        if !peer.alive && !puppet.dead {
            puppet.dead = true;
            unsafe {
                damageable(hook, puppet.entity);
                set_health(hook, puppet.entity, 0);
            }
        } else if peer.alive && puppet.dead {
            puppet.dead = false;
            unsafe {
                if has_native(hook, id::RESURRECT_PED) {
                    call(hook, id::RESURRECT_PED, &puppet.entity.cells());
                }
                let [pa, pb] = puppet.entity.cells();
                call(hook, id::SET_ENTITY_INVINCIBLE, &[pa, pb, 1]);
                set_health(hook, puppet.entity, 200);
            }
        }
        if puppet.dead {
            continue;
        }
        puppet.downed = peer.pf & PF_DOWNED != 0;
        // Real outfit sync via pedWornEquip (calls scriptWait internally): at most 1 piece every 2 s.
        if !peer.outfit.is_empty()
            && now >= puppet.outfit_at
            && let Some(equip) = hook.ped_worn_equip
            && let Some(piece) = peer
                .outfit
                .iter()
                .find(|k| !puppet.outfit_applied.contains(k) && !puppet.outfit_failed.contains(k))
        {
            puppet.outfit_at = now + Duration::from_secs(2);
            if unsafe { equip(puppet.entity, piece.as_ptr()) } != 0 {
                puppet.outfit_applied.push(*piece);
            } else {
                puppet.outfit_failed.push(*piece);
            }
        }
        // The gun this player is carrying, in the puppet's hands: what is
        // pointed at you across the street is what their game says is there.
        if peer.gun.w != puppet.gun && now >= puppet.gun_at {
            puppet.gun_at = now + Duration::from_secs(4);
            if unsafe { arm_puppet(hook, spawner, puppet.entity, peer.gun.w) } {
                puppet.gun = peer.gun.w;
                log_line(
                    hook,
                    &format!("{} carries 0x{:08X}", peer.name, peer.gun.w),
                );
            }
        }
        // On clients, pin a blue friendly map marker on the host puppet.
        if is_client && cfg.story_coop && host_uid.as_deref() == Some(uid.as_str()) {
            if puppet.blip == 0 {
                puppet.blip = unsafe { attach_marker(hook, puppet.entity, VH_MARKER_FRIENDLY, VH_MARKER_COLOUR_LIGHT_BLUE) };
            }
        } else if puppet.blip != 0 {
            unsafe { remove_marker(hook, puppet.blip) };
            puppet.blip = 0;
        }
        if let Some(ride) = peer.vehicle {
            // Host side: a client riding as passenger inside our car uses a free
            // seat in our vehicle instead of spawning a duplicate car. Never
            // evict story NPCs if every seat is occupied.
            if is_host && cfg.story_coop && ride.rd {
                if let Some(car) = puppet.ride.take() {
                    unsafe { delete(hook, car) };
                }
                puppet.ride_model = 0;
                puppet.stride = None;
                unsafe { drop_guide(hook, puppet.entity, puppet.guide.take()) };
                if let Some(own_car) = unsafe { vehicle_in(hook, ped) } {
                    if unsafe { vehicle_in(hook, puppet.entity) } != Some(own_car) {
                        if let Some(seat) = unsafe { find_free_passenger_seat(hook, own_car, ride.st) } {
                            if puppet.hidden_passenger {
                                unsafe { call(hook, id::SET_ENTITY_VISIBLE, &[puppet.entity.a, puppet.entity.b, 1]) };
                                puppet.hidden_passenger = false;
                            }
                            unsafe { sit_in(hook, puppet.entity, own_car, seat) };
                        } else {
                            if !puppet.hidden_passenger {
                                unsafe { call(hook, id::SET_ENTITY_VISIBLE, &[puppet.entity.a, puppet.entity.b, 0]) };
                                puppet.hidden_passenger = true;
                            }
                            unsafe { place(hook, puppet.entity, [peer.p[0], peer.p[1], peer.p[2] + 3.0]) };
                        }
                    } else if puppet.hidden_passenger {
                        unsafe { call(hook, id::SET_ENTITY_VISIBLE, &[puppet.entity.a, puppet.entity.b, 1]) };
                        puppet.hidden_passenger = false;
                    }
                }
                continue;
            }
            if puppet.hidden_passenger {
                unsafe { call(hook, id::SET_ENTITY_VISIBLE, &[puppet.entity.a, puppet.entity.b, 1]) };
                puppet.hidden_passenger = false;
            }
            // This player is in a car: the car is what moves and the puppet
            // rides in it, so the other side sees a car drive up rather than
            // a pedestrian running after one.
            if ride.m != 0 && puppet.ride_model != ride.m {
                log_line(
                    hook,
                    &format!("{} is in a car 0x{:016X}", peer.name, ride.m),
                );
            }
            let along = unsafe {
                ride_along(
                    hook,
                    &mut neighbourhood.stream,
                    spawner,
                    puppet,
                    ride,
                    &peer.plate,
                    &peer.veh_parts,
                    dt,
                    now,
                )
            };
            if along {
                // Seated: whatever walk it was on ended at the door, and the
                // guide it followed is no use in a car.
                puppet.stride = None;
                unsafe { drop_guide(hook, puppet.entity, puppet.guide.take()) };
                continue;
            }
            // The car's model never streamed (a peer's game may name one this
            // build does not have): fall through and draw them on foot.
            if let Some(car) = puppet.ride.take() {
                unsafe { delete(hook, car) };
            }
            puppet.ride_model = 0;
            puppet.glide = Glide::new(peer.p, peer.h, now);
        }
        if puppet.hidden_passenger {
            unsafe { call(hook, id::SET_ENTITY_VISIBLE, &[puppet.entity.a, puppet.entity.b, 1]) };
            puppet.hidden_passenger = false;
        }
        if let Some(car) = puppet.ride.take() {
            // Out of the car: it is not ours any more, and the ped is back on
            // its own feet wherever the packet says.
            unsafe { delete(hook, car) };
            puppet.ride_model = 0;
            puppet.glide = Glide::new(peer.p, peer.h, now);
        }
        // Between two packets the puppet walks the segment they describe, one
        // frame at a time: no placement is left to a whole packet's worth of
        // ground, so a peer who walks is drawn walking instead of jumping five
        // metres every time a packet lands.  Tasking the ped was tried and is
        // what read as a teleport: the engine's task starts after the packet's
        // position is already stale, and a task that never finishes is only
        // corrected by a placement -- which is a jump.
        let (goal, goal_h) = puppet.glide.sample(now);
        // One placement per frame, on the segment the last two packets
        // describe: that is what reads as a walk instead of a jump, and it
        // stays.  What it lacked is legs.  The two earlier attempts at a walk
        // task each failed for a reason of their own, and neither was the
        // task: the first aimed it 25 m ahead and then placed the ped every
        // frame with the placement's "keep tasks" flag at 0, which threw the
        // task away again in the same frame; the second left the ped alone but
        // aimed the task one metre ahead four times a second, a walk too short
        // to start, and read its status under a name the engine does not file
        // it by (see `SCRIPT_TASK_WALK_NAME`), so `7` said nothing.  Here the
        // task is the long one, given once and re-aimed only when the peer
        // turns or changes pace, and the placement keeps it (`carry_walking`):
        // the task plays the gait, the placement keeps the spot.
        if peer.seen != puppet.heard {
            // A packet landed, whether or not it moved the peer.  The glide is
            // only shown the ones that did, so it never learns of a stop: its
            // last segment stays a walking one.  The pacer is shown them all.
            puppet.heard = peer.seen;
            puppet.pacer.heard(peer.p, peer.seen);
        }
        let going = puppet.pacer.pace(now);
        let velocity = puppet.glide.velocity();
        // The automatic way (`gait=11`, in the settings or the legs test's
        // tour) puts each double on the way it has found for it.
        let asked = mode;
        let mode = if asked == legs::AUTO { puppet.auto.mode() } else { asked };
        // Set when the ped must be put on its spot whether or not that spot
        // has moved: its legs may have carried it off.
        let mut settle = false;
        if puppet.mode != mode {
            // Another way of giving a double legs (the legs test moves on):
            // what the last one left on the ped goes first, its guide too.
            unsafe {
                clear_tasks(hook, puppet.entity);
                if matches!(puppet.mode, 2 | 3 | 13 | 16) {
                    force_motion(hook, puppet.entity, id::MOTION_IDLE);
                }
                drop_guide(hook, puppet.entity, puppet.guide.take());
            }
            puppet.stride = None;
            puppet.mode = mode;
            settle = true;
        }
        let moved =
            apart(puppet.p, goal) > 0.001 || shortest_angle(goal_h - puppet.h).abs() > 0.001;
        // A spot that has stopped moving is a peer standing (or a late
        // packet): no push along a way nobody is going any more.
        let push = if moved { velocity } else { [0.0; 3] };
        // A peer off the ground (flying in a noclip, on a ladder,
        // swimming, or where this game has no floor) cannot be walked after:
        // its double is placed where its packets say on every frame, moved or
        // not, as a double with no legs is (and so that one hanging in the air
        // does not drop), and is back on its legs when the peer lands.  A
        // peer that falls is left alone: its double falls after it.
        let flying = cfg.in_air && {
            let (up, landed) = unsafe {
                aloft_frame(hook, puppet, &peer.name, peer.p, mode, going, neighbourhood.gauge.trusted(), now)
            };
            settle |= landed;
            up
        };
        if flying {
            unsafe {
                carry(hook, puppet.entity, goal, push);
                set_heading(hook, puppet.entity, goal_h);
            }
            puppet.p = goal;
            puppet.h = goal_h;
        } else if legs::guided(mode) {
            unsafe {
                guided_frame(
                    hook,
                    spawner,
                    &mut neighbourhood.stream,
                    puppet,
                    &peer.name,
                    Order { mode, going, goal, goal_h, velocity, push, moved, settle },
                    cfg.legs_test != 0,
                    now,
                )
            };
        } else {
            match going.filter(|_| mode != 0) {
                Some(pace) => {
                    let way = velocity[1].atan2(velocity[0]);
                    let due = match &puppet.stride {
                        None => true,
                        Some(stride) => {
                            now >= stride.at + STRIDE_PAUSE
                                && (stride.pace != pace
                                    || shortest_angle(way - stride.way).abs() > STRIDE_TURN
                                    || now >= stride.at + STRIDE_RENEW
                                    || flat(goal, stride.to) < STRIDE_LEFT)
                        }
                    };
                    if due && let Some(ahead) = puppet.glide.carrot(STRIDE_AHEAD) {
                        unsafe {
                            if puppet.stride.is_none() {
                                keep_task(hook, puppet.entity);
                            }
                            if !matches!(mode, 3 | 13) {
                                let cells = walk_cells(mode);
                                task_stride(hook, puppet.entity, ahead, pace.blend(), cells);
                                if cfg.legs_test != 0 {
                                    // Whether the engine took it at all, in the
                                    // very frame it was given.
                                    let status = walk_status(hook, puppet.entity);
                                    legs_note(
                                        hook,
                                        &format!(
                                            "order to {} gait={mode} {pace:?} (time {}, last cell {:.1}): status {status} at once",
                                            peer.name, cells.time, cells.last
                                        ),
                                    );
                                }
                            }
                            if matches!(mode, 2 | 3 | 13) {
                                force_motion(hook, puppet.entity, motion_of(pace));
                            }
                        }
                        puppet.stride = Some(Stride { pace, way, at: now, to: ahead });
                    }
                }
                None => {
                    if puppet.stride.take().is_some() {
                        unsafe {
                            clear_tasks(hook, puppet.entity);
                            if matches!(mode, 2 | 3 | 13) {
                                force_motion(hook, puppet.entity, id::MOTION_IDLE);
                            }
                        }
                        settle = true;
                    }
                }
            }
            if puppet.stride.is_some() && mode == 13 {
                // Forced into its gait every frame and pushed onto its spot,
                // never put on it while it moves (that stops the legs): turned
                // only when it faces well away from its way.
                let here = unsafe { coords(hook, puppet.entity) };
                puppet.pushed = None;
                unsafe {
                    if let Some(stride) = &puppet.stride {
                        force_motion(hook, puppet.entity, motion_of(stride.pace));
                    }
                    if settle || apart(here, goal) > legs::PUSH_FAR {
                        carry_walking(hook, puppet.entity, goal, push);
                        set_heading(hook, puppet.entity, goal_h);
                    } else {
                        if shortest_angle(goal_h - heading(hook, puppet.entity)).abs() > HEADING_SLACK {
                            set_heading(hook, puppet.entity, goal_h);
                        }
                        puppet.pushed = push_double(hook, puppet.entity, goal, false, Some(push), legs::PUSH_MAX_FED);
                    }
                }
                puppet.p = goal;
                puppet.h = goal_h;
            } else if puppet.stride.is_some() && mode == 4 {
                // On its own legs, and left to them: the engine moves the ped, and
                // it is put back only when it has strayed.
                let here = unsafe { coords(hook, puppet.entity) };
                if apart(here, goal) > LOOSE_GAP {
                    unsafe {
                        carry_walking(hook, puppet.entity, goal, push);
                        set_heading(hook, puppet.entity, goal_h);
                    }
                }
                puppet.p = goal;
                puppet.h = goal_h;
            } else if puppet.stride.is_some() {
                // Walking on its task and held on the segment, every frame, moved
                // or not: a double whose peer has just stopped steps on the spot
                // for a moment instead of walking off towards the far point.
                puppet.p = goal;
                puppet.h = goal_h;
                unsafe {
                    if mode == 5 {
                        place_walking(hook, puppet.entity, goal);
                    } else {
                        carry_walking(hook, puppet.entity, goal, push);
                    }
                    set_heading(hook, puppet.entity, goal_h);
                    if mode == 3 {
                        // With no task to keep the state up, it is asked for on
                        // every frame (without a reset, so the clip runs on).
                        if let Some(stride) = &puppet.stride {
                            force_motion(hook, puppet.entity, motion_of(stride.pace));
                        }
                    }
                }
            } else if settle || moved {
                puppet.p = goal;
                puppet.h = goal_h;
                unsafe {
                    carry(hook, puppet.entity, goal, push);
                    set_heading(hook, puppet.entity, goal_h);
                }
            }
        }
        if asked == legs::AUTO {
            // Judged only where the player can see it walk.
            let near = unsafe { coords(hook, ped) }
                .iter()
                .zip(unsafe { coords(hook, puppet.entity) })
                .map(|(a, b)| (a - b) * (a - b))
                .sum::<f32>()
                < legs::JUDGE_REACH * legs::JUDGE_REACH;
            // A double far from the player is not animated at all.  (In a
            // lobby a way that walks was given up for a peer who was only
            // ever moving a long way off.)
            // Nor is one that is placed for a peer off the ground.
            if near && !flying {
                unsafe { auto_frame(hook, puppet, &peer.name, mode, going, cfg.legs_test != 0, now) };
            } else {
                puppet.auto.pause(now);
            }
        }
        unsafe { sync_puppet_posture(hook, puppet, peer.pf, now) };
        unsafe { gait_note(hook, puppet, &peer.name, asked, mode, going, goal, cfg, now) };
    }
    if cfg.legs_test != 0 {
        unsafe { probe_frame(hook, legs_test, puppets, (ped, on_foot), legs::trials(cfg.legs_test), now) };
        let drawn = [legs_test.uid(), legs_test.uid_far()]
            .iter()
            .any(|uid| puppets.get(uid).is_some_and(|puppet| puppet.entity.valid()));
        let banner = Banner {
            step: legs_at,
            trial: legs_test.probe.showing(now),
            trials: legs_test.probe.trials,
            laid: legs_test.line.is_some(),
            drawn,
            refused: legs_test.refused.as_deref(),
        };
        unsafe { legs_banner(hook, &banner) };
    }

    puppets.retain(|uid, puppet| {
        if peers.iter().any(|(peer_uid, _)| peer_uid == uid) {
            return true;
        }
        unsafe {
            remove_marker(hook, puppet.blip);
            drop_guide(hook, puppet.entity, puppet.guide.take());
            delete(hook, puppet.entity);
            if let Some(car) = puppet.ride {
                delete(hook, car);
            }
        }
        false
    });

    unsafe { replay_shots(hook, shared, puppets) };
    unsafe {
        story_rt.step(
            hook,
            spawner,
            &mut neighbourhood.stream,
            shared,
            cfg,
            ped,
            puppets,
            &neighbourhood.puppets,
            &peers,
            combat.last_impact(),
            now,
        );
        story_rt.draw_world_overlays(hook, shared, cfg, ped, &peers, now);
    }
    unsafe { hud(hook, shared) };
}

// ---- Story Co-op runtime & media streaming ---------------------------------

const STORY_POLL_EVERY: Duration = Duration::from_millis(200);
const FLOW_RETRY_EVERY: Duration = Duration::from_secs(2);
const VIDEO_FRESH_WINDOW: Duration = Duration::from_secs(3);
const BOARD_RETRY_WINDOW: Duration = Duration::from_secs(3);
const SUBTITLE_HOLD: Duration = Duration::from_secs(4);
const STREAM_BIND_RETRY: Duration = Duration::from_secs(3);
const STREAM_CONNECT_RETRY: Duration = Duration::from_millis(1500);
const AUDIO_CHUNK_FRAMES: usize = 960; // 20 ms at 48 kHz
const AUDIO_CHUNK_SAMPLES: usize = AUDIO_CHUNK_FRAMES * codec::AUDIO_CHANNELS as usize;

const PING_TTL: Duration = Duration::from_secs(12);
const MAX_ACTIVE_PINGS: usize = 6;
const REVIVE_RANGE: f32 = 3.5;
const BOOM_DEDUP_TTL: Duration = Duration::from_millis(1500);
const BOOM_DEDUP_RADIUS: f32 = 8.0;
const BOOM_POLL_EVERY: Duration = Duration::from_millis(150);

struct ActivePing {
    name: String,
    p: [f32; 3],
    kind: u8,
    until: Instant,
    blip: i32,
}

#[derive(Default)]
struct PartnerController {
    original_ped: Entity,
    partner_ped: Entity,
    active_model: u64,
    retry_at: Option<Instant>,
}

impl PartnerController {
    unsafe fn restore(&mut self, hook: &Hook, current_ped: Entity) {
        if self.original_ped.valid() && unsafe { exists(hook, self.original_ped) } {
            let pos = if current_ped.valid() && unsafe { exists(hook, current_ped) } {
                unsafe { coords(hook, current_ped) }
            } else {
                unsafe { coords(hook, self.original_ped) }
            };
            let hdg = if current_ped.valid() && unsafe { exists(hook, current_ped) } {
                unsafe { heading(hook, current_ped) }
            } else {
                0.0
            };
            let [oa, ob] = self.original_ped.cells();
            unsafe {
                call(hook, id::FREEZE_ENTITY_POSITION, &[oa, ob, 0]);
                call(hook, id::SET_ENTITY_COLLISION, &[oa, ob, 1, 1, 1]);
                call(hook, id::SET_ENTITY_VISIBLE, &[oa, ob, 1]);
                place(hook, self.original_ped, pos);
                set_heading(hook, self.original_ped, hdg);
                if has_native(hook, id::VI_CHANGE_PLAYER_PED) {
                    call(hook, id::VI_CHANGE_PLAYER_PED, &[0, oa, ob, 0, 1, 0]);
                }
            }
        }
        if self.partner_ped.valid() && unsafe { exists(hook, self.partner_ped) } {
            unsafe { delete(hook, self.partner_ped) };
        }
        self.original_ped = Entity::default();
        self.partner_ped = Entity::default();
        self.active_model = 0;
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn step(
        &mut self,
        hook: &Hook,
        spawner: &mut create::Spawner,
        stream: &mut Stream,
        ped: Entity,
        host_model: u64,
        enabled: bool,
        safe_to_swap: bool,
        now: Instant,
    ) {
        if !enabled {
            if self.partner_ped.valid() {
                unsafe { self.restore(hook, ped) };
            }
            return;
        }
        if !safe_to_swap || host_model == 0 || !ped.valid() {
            return;
        }
        if self.retry_at.is_some_and(|t| now < t) {
            return;
        }
        let Some(want) = story::partner_lead_model(host_model) else {
            return;
        };
        let cur_model = unsafe { cell(hook, id::GET_ENTITY_MODEL, &ped.cells()) };
        if cur_model == want {
            self.active_model = want;
            return;
        }
        if !unsafe { stream.ready(hook, want, now) } {
            return;
        }
        self.retry_at = Some(now + Duration::from_secs(5));
        if !unsafe { has_native(hook, id::VI_CHANGE_PLAYER_PED) } {
            return;
        }
        let pos = unsafe { coords(hook, ped) };
        let hdg = unsafe { heading(hook, ped) };
        let old_partner = self.partner_ped;
        let orig = if self.original_ped.valid() && unsafe { exists(hook, self.original_ped) } {
            self.original_ped
        } else {
            ped
        };
        match spawner.ped(hook, want, pos, hdg) {
            Ok(new_ped) => {
                unsafe {
                    show_ped(hook, new_ped);
                    give_body(hook, new_ped);
                    let [na, nb] = new_ped.cells();
                    let ok = cell(hook, id::VI_CHANGE_PLAYER_PED, &[0, na, nb, 0, 1, 0]) & 0xFF != 0;
                    if ok {
                        let [oa, ob] = orig.cells();
                        if orig != new_ped && exists(hook, orig) {
                            call(hook, id::SET_ENTITY_VISIBLE, &[oa, ob, 0]);
                            call(hook, id::SET_ENTITY_COLLISION, &[oa, ob, 0, 0, 0]);
                            call(hook, id::FREEZE_ENTITY_POSITION, &[oa, ob, 1]);
                        }
                        if old_partner.valid() && old_partner != orig && old_partner != new_ped {
                            delete(hook, old_partner);
                        }
                        self.original_ped = orig;
                        self.partner_ped = new_ped;
                        self.active_model = want;
                        log_line(hook, &format!("story: auto-partner switched to 0x{want:016X}"));
                    } else {
                        delete(hook, new_ped);
                    }
                }
            }
            Err(why) => {
                log_line(hook, &format!("story: auto-partner spawn failed: {why}"));
            }
        }
    }
}

/// Per-frame Story Co-op state machine running on ViceHook's script fiber.
struct StoryRuntime {
    next_host_poll: Instant,
    cutscene: CutsceneDetector,
    rally: RallyTracker,
    paused_local_flow: bool,
    next_flow_try: Instant,
    next_save_hold: Instant,
    held_saves_mask: u32,
    was_in_mission: bool,
    shown_objective: String,
    cutscene_tex: i32,
    cutscene_seq_drawn: u64,
    cutscene_invincible: bool,
    pending_board_until: Option<Instant>,
    warned_no_tex: bool,
    last_subtitle_count: Option<i32>,
    subtitle_until: Option<Instant>,
    partner: PartnerController,
    downed: DownedState,
    downed_secs_left: u64,
    revive_prompt: i32,
    revive_target_uid: String,
    revive_target_name: String,
    revive_sent_at: Option<Instant>,
    prev_pad_a: bool,
    prev_e_key: bool,
    cash: CashTracker,
    last_reward_seq: Option<u32>,
    last_weapon_sync: Instant,
    waypoint_blip: i32,
    waypoint_pos: Option<[f32; 3]>,
    pings: Vec<ActivePing>,
    last_radio: u32,
    local_plate: String,
    local_veh_parts: Vec<u32>,
    local_veh_car: Entity,
    next_veh_meta: Instant,
    local_outfit: Vec<[u8; 12]>,
    next_outfit_read: Instant,
    recent_booms: Vec<([f32; 3], Instant)>,
    next_boom_poll: Instant,
}

impl StoryRuntime {
    fn new() -> StoryRuntime {
        let now = Instant::now();
        StoryRuntime {
            next_host_poll: now,
            cutscene: CutsceneDetector::new(),
            rally: RallyTracker::new(),
            paused_local_flow: false,
            next_flow_try: now,
            next_save_hold: now,
            held_saves_mask: 0,
            was_in_mission: false,
            shown_objective: String::new(),
            cutscene_tex: -1,
            cutscene_seq_drawn: 0,
            cutscene_invincible: false,
            pending_board_until: None,
            warned_no_tex: false,
            last_subtitle_count: None,
            subtitle_until: None,
            partner: PartnerController::default(),
            downed: DownedState::new(),
            downed_secs_left: 0,
            revive_prompt: 0,
            revive_target_uid: String::new(),
            revive_target_name: String::new(),
            revive_sent_at: None,
            prev_pad_a: false,
            prev_e_key: false,
            cash: CashTracker::new(),
            last_reward_seq: None,
            last_weapon_sync: now - Duration::from_secs(5),
            waypoint_blip: 0,
            waypoint_pos: None,
            pings: Vec::new(),
            last_radio: 0,
            local_plate: String::new(),
            local_veh_parts: Vec::new(),
            local_veh_car: Entity::default(),
            next_veh_meta: now,
            local_outfit: Vec::new(),
            next_outfit_read: now,
            recent_booms: Vec::new(),
            next_boom_poll: now,
        }
    }

    fn release_held_saves(&mut self, hook: &Hook) {
        if self.held_saves_mask != 0 {
            if let Some(drop_saves) = hook.drop_held_saves {
                unsafe { drop_saves(self.held_saves_mask) };
            }
            self.held_saves_mask = 0;
        }
    }

    unsafe fn clear_revive_prompt(&mut self, hook: &Hook) {
        if self.revive_prompt > 0 {
            if let Some(del) = hook.hud_prompt_delete {
                unsafe { del(self.revive_prompt) };
            }
            self.revive_prompt = 0;
        }
        self.revive_target_uid.clear();
        self.revive_target_name.clear();
    }

    unsafe fn cleanup_prompts_and_markers(&mut self, hook: &Hook) {
        unsafe { self.clear_revive_prompt(hook) };
        if self.waypoint_blip > 0 {
            unsafe { remove_marker(hook, self.waypoint_blip) };
            self.waypoint_blip = 0;
        }
        self.waypoint_pos = None;
        for p in self.pings.drain(..) {
            unsafe { remove_marker(hook, p.blip) };
        }
    }

    unsafe fn poll_local_meta(&mut self, hook: &Hook, ped: Entity, now: Instant) {
        if !ped.valid() {
            self.local_plate.clear();
            self.local_veh_parts.clear();
            self.local_veh_car = Entity::default();
            self.local_outfit.clear();
            return;
        }
        if let Some(car) = unsafe { vehicle_in(hook, ped) } {
            if car != self.local_veh_car || now >= self.next_veh_meta {
                self.local_veh_car = car;
                self.next_veh_meta = now + Duration::from_secs(2);
                self.local_plate = unsafe { read_vehicle_plate(hook, car) };
                self.local_veh_parts = unsafe { read_vehicle_parts(hook, car) };
            }
        } else if self.local_veh_car.valid() {
            self.local_veh_car = Entity::default();
            self.local_plate.clear();
            self.local_veh_parts.clear();
        }
        if now >= self.next_outfit_read {
            self.next_outfit_read = now + Duration::from_secs(4);
            self.local_outfit = unsafe { read_worn_keys(hook, ped) };
        }
    }

    fn record_boom(&mut self, pos: [f32; 3], now: Instant) {
        self.recent_booms.retain(|(_, at)| now.saturating_duration_since(*at) < BOOM_DEDUP_TTL);
        if self.recent_booms.len() < 16 {
            self.recent_booms.push((pos, now));
        }
    }

    fn near_recent_boom(&mut self, pos: [f32; 3], now: Instant) -> bool {
        self.recent_booms.retain(|(_, at)| now.saturating_duration_since(*at) < BOOM_DEDUP_TTL);
        self.recent_booms.iter().any(|(p, _)| apart(*p, pos) <= BOOM_DEDUP_RADIUS)
    }

    unsafe fn step_explosions(
        &mut self,
        hook: &Hook,
        shared: &Shared,
        ped: Entity,
        is_host: bool,
        last_impact: Option<([f32; 3], Instant)>,
        now: Instant,
    ) {
        // Replay incoming explosions from lobby peers (max 4/tick).
        for (_, boom) in shared.take_booms_in().into_iter().take(4) {
            if !self.near_recent_boom(boom.p, now) {
                self.record_boom(boom.p, now);
                let owner = if is_host && ped.valid() { Some(ped) } else { None };
                unsafe { spawn_explosion(hook, owner, boom.p, boom.ek, boom.sc) };
            }
        }
        // Detect new local explosions near our recent shot impact or around us.
        if now < self.next_boom_poll || !unsafe { has_native(hook, id::IS_EXPLOSION_IN_SPHERE) } {
            return;
        }
        self.next_boom_poll = now + BOOM_POLL_EVERY;
        let check = |pos: [f32; 3], radius: f32| -> bool {
            let [xy, z] = pack(pos);
            unsafe {
                cell(
                    hook,
                    id::IS_EXPLOSION_IN_SPHERE,
                    &[(-1i64) as u64, xy, z, u64::from(radius.to_bits())],
                ) & 0xFF
                    != 0
            }
        };
        if let Some((impact, at)) = last_impact
            && now.saturating_duration_since(at) <= Duration::from_millis(2500)
            && !self.near_recent_boom(impact, now)
            && check(impact, 6.0)
        {
            self.record_boom(impact, now);
            shared.push_boom_out(Boom::new(impact, 2, 1.0));
        } else if ped.valid() {
            let me = unsafe { coords(hook, ped) };
            if !self.near_recent_boom(me, now) && check(me, 20.0) {
                self.record_boom(me, now);
                shared.push_boom_out(Boom::new(me, 2, 1.0));
            }
        }
    }

    unsafe fn step_pings(
        &mut self,
        hook: &Hook,
        shared: &Shared,
        ped: Entity,
        my_name: &str,
        remotes: &HashMap<usize, Remote>,
        now: Instant,
    ) {
        self.pings.retain(|ping| {
            if now >= ping.until {
                unsafe { remove_marker(hook, ping.blip) };
                false
            } else {
                true
            }
        });
        let push_ping = |pings: &mut Vec<ActivePing>, name: String, p: [f32; 3], kind: u8| {
            let colour = match kind {
                PING_ENEMY => VH_MARKER_COLOUR_RED,
                PING_VEHICLE => VH_MARKER_COLOUR_YELLOW,
                _ => VH_MARKER_COLOUR_LIGHT_BLUE,
            };
            let blip = unsafe { add_pos_marker(hook, p, VH_MARKER_OBJECTIVE, colour, 0.7) };
            if pings.len() >= MAX_ACTIVE_PINGS {
                let old = pings.remove(0);
                unsafe { remove_marker(hook, old.blip) };
            }
            pings.push(ActivePing { name, p, kind, until: now + PING_TTL, blip });
        };
        for (_, ping) in shared.take_pings_in() {
            let who = if ping.n.is_empty() { "Ally".to_string() } else { ping.n };
            push_ping(&mut self.pings, who, ping.p, ping.k);
        }
        if shared.take_ping_request() && ped.valid() {
            let at = unsafe { coords(hook, ped) };
            let (origin, dir) = match unsafe { cam_aim_ray(hook, at) } {
                Some((cp, cd)) => ([cp[0] + cd[0] * 1.5, cp[1] + cd[1] * 1.5, cp[2] + cd[2] * 1.5], cd),
                None => {
                    let f = unsafe { forward(hook, ped) };
                    ([at[0] + f[0] * 0.8, at[1] + f[1] * 0.8, at[2] + 1.2], f)
                }
            };
            let far = [origin[0] + dir[0] * 120.0, origin[1] + dir[1] * 120.0, origin[2] + dir[2] * 120.0];
            let (pos, hit_ent) = match unsafe { probe_entity(hook, origin, far, ped) } {
                Some((p, e)) => (p, e.valid().then_some(e)),
                None => ([origin[0] + dir[0] * 35.0, origin[1] + dir[1] * 35.0, origin[2] + dir[2] * 35.0], None),
            };
            let target = hit_ent.or_else(|| unsafe { free_aim_entity(hook) });
            let kind = if let Some(ent) = target {
                if let Some(r) = remotes.values().find(|r| r.entity == ent) {
                    if r.seen.k == entities::VEHICLE { PING_VEHICLE } else { PING_ENEMY }
                } else if unsafe { cell(hook, id::IS_ENTITY_A_VEHICLE, &ent.cells()) } & 0xFF != 0 {
                    PING_VEHICLE
                } else if unsafe { cell(hook, id::IS_ENTITY_A_PED, &ent.cells()) } & 0xFF != 0 {
                    PING_ENEMY
                } else {
                    PING_POINT
                }
            } else {
                PING_POINT
            };
            let who = if my_name.is_empty() { "You".to_string() } else { my_name.to_string() };
            shared.push_ping_out(Ping::new(&who, pos, kind));
            push_ping(&mut self.pings, who, pos, kind);
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn step_revive(
        &mut self,
        hook: &Hook,
        shared: &Shared,
        cfg: &Config,
        ped: Entity,
        peers: &[(String, Peer)],
        my_name: &str,
        in_cutscene: bool,
        now: Instant,
    ) {
        let my_uid = shared.my_uid();
        let revives = shared.take_revives_in();
        if !cfg.story_coop || !cfg.story_revive || !ped.valid() {
            if self.downed.is_downed() {
                self.downed.reset();
                self.downed_secs_left = 0;
                let [pa, pb] = ped.cells();
                if ped.valid() {
                    unsafe {
                        call(hook, id::FREEZE_ENTITY_POSITION, &[pa, pb, 0]);
                        call(hook, id::SET_ENTITY_INVINCIBLE, &[pa, pb, 0]);
                    }
                }
            }
            unsafe { self.clear_revive_prompt(hook) };
            return;
        }

        // Handle incoming revive signals targeting us.
        for (_, rev) in revives {
            let for_me = rev.target.is_empty() || (!my_uid.is_empty() && rev.target == my_uid);
            if for_me && self.downed.receive_revive(&rev.n, now) {
                self.downed_secs_left = 0;
                let [pa, pb] = ped.cells();
                unsafe {
                    call(hook, id::FREEZE_ENTITY_POSITION, &[pa, pb, 0]);
                    call(hook, id::SET_ENTITY_INVINCIBLE, &[pa, pb, 0]);
                    clear_tasks(hook, ped);
                    set_health(hook, ped, 120);
                    let who = if rev.n.is_empty() { "TEAMMATE" } else { rev.n.as_str() };
                    show_toast(hook, &format!("REVIVED BY {who}"), 4.0);
                }
            }
        }

        let hp = unsafe { health(hook, ped) };
        let dead = unsafe { dead_or_dying(hook, ped) };
        let has_alive_peer = peers.iter().any(|(_, p)| p.alive && p.pf & PF_DOWNED == 0);
        if !in_cutscene && has_alive_peer && self.downed.can_enter(now) && (hp <= 25 || dead) {
            self.downed.enter(now);
            let [pa, pb] = ped.cells();
            unsafe {
                if dead && has_native(hook, id::RESURRECT_PED) {
                    call(hook, id::RESURRECT_PED, &[pa, pb]);
                }
                set_health(hook, ped, 25);
                call(hook, id::SET_ENTITY_INVINCIBLE, &[pa, pb, 1]);
                call(hook, id::FREEZE_ENTITY_POSITION, &[pa, pb, 1]);
                if has_native(hook, id::TASK_DUCK) {
                    call(hook, id::TASK_DUCK, &[pa, pb, 30_000]);
                }
                show_toast(hook, "DOWNED! WAIT FOR REVIVE OR PRESS BACKSPACE", 5.0);
            }
        }

        match self.downed.step(now) {
            DownedTick::Active(secs) => {
                self.downed_secs_left = secs;
                if let Some(block) = hook.block_game_input {
                    unsafe { block(VH_BLOCK_KEYBOARD | VH_BLOCK_PAD_NAV | VH_BLOCK_MOUSE) };
                }
                // Backspace gives up immediately.
                if (unsafe { GetAsyncKeyState(0x08) } as u16) & 0x8000 != 0 {
                    self.downed.give_up(now);
                    self.downed_secs_left = 0;
                    let [pa, pb] = ped.cells();
                    unsafe {
                        call(hook, id::FREEZE_ENTITY_POSITION, &[pa, pb, 0]);
                        call(hook, id::SET_ENTITY_INVINCIBLE, &[pa, pb, 0]);
                        set_health(hook, ped, 0);
                    }
                }
                unsafe { self.clear_revive_prompt(hook) };
                return;
            }
            DownedTick::TimedOut => {
                self.downed_secs_left = 0;
                let [pa, pb] = ped.cells();
                unsafe {
                    call(hook, id::FREEZE_ENTITY_POSITION, &[pa, pb, 0]);
                    call(hook, id::SET_ENTITY_INVINCIBLE, &[pa, pb, 0]);
                    set_health(hook, ped, 0);
                }
            }
            DownedTick::Clear => {
                self.downed_secs_left = 0;
            }
        }

        // Check if a downed teammate is nearby to revive.
        let my_pos = unsafe { coords(hook, ped) };
        let nearby_downed = peers
            .iter()
            .filter(|(_, p)| p.pf & PF_DOWNED != 0)
            .map(|(uid, p)| (uid, p, apart(my_pos, p.p)))
            .filter(|(_, _, d)| *d <= REVIVE_RANGE)
            .min_by(|a, b| a.2.total_cmp(&b.2));

        let mut pad_a_edge = false;
        if let Some(get_pad) = hook.get_pad_state {
            let mut pad = VhPad::default();
            if unsafe { get_pad(&mut pad) } != 0 {
                let down = pad.buttons & PAD_A != 0;
                pad_a_edge = down && !self.prev_pad_a;
                self.prev_pad_a = down;
            } else {
                self.prev_pad_a = false;
            }
        }
        let e_down = (unsafe { GetAsyncKeyState(0x45) } as u16) & 0x8000 != 0;
        let e_edge = e_down && !self.prev_e_key;
        self.prev_e_key = e_down;

        if let Some((uid, peer, _)) = nearby_downed {
            if self.revive_target_uid != *uid {
                unsafe { self.clear_revive_prompt(hook) };
                self.revive_target_uid = uid.clone();
                self.revive_target_name = peer.name.clone();
                if let Some(prompt_fn) = hook.hud_prompt
                    && let Ok(label) = CString::new(format!("REVIVE {}", peer.name.replace('\0', "")))
                {
                    self.revive_prompt = unsafe { prompt_fn(label.as_ptr() as *const u8) };
                }
            }
            let prompt_pressed = self.revive_prompt > 0
                && hook
                    .hud_prompt_pressed
                    .is_some_and(|f| unsafe { f(self.revive_prompt) != 0 });
            let debounced = self
                .revive_sent_at
                .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(1500));
            if debounced && (prompt_pressed || e_edge || pad_a_edge) {
                self.revive_sent_at = Some(now);
                shared.push_revive_out(Revive::new(my_name, uid));
                unsafe { show_toast(hook, &format!("REVIVING {}...", peer.name), 2.5) };
            }
        } else if !self.revive_target_uid.is_empty() || self.revive_prompt > 0 {
            unsafe { self.clear_revive_prompt(hook) };
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn step(
        &mut self,
        hook: &Hook,
        spawner: &mut create::Spawner,
        stream: &mut Stream,
        shared: &Shared,
        cfg: &Config,
        ped: Entity,
        puppets: &HashMap<String, Puppet>,
        remotes: &HashMap<usize, Remote>,
        peers: &[(String, Peer)],
        last_impact: Option<([f32; 3], Instant)>,
        now: Instant,
    ) {
        let status = shared.status();
        let is_host = status.connected && status.role == "host" && cfg.story_coop;
        let is_client = status.connected && status.role == "client" && cfg.story_coop;

        if status.connected {
            unsafe { self.step_pings(hook, shared, ped, &status.name, remotes, now) };
            if cfg.story_coop {
                unsafe { self.step_explosions(hook, shared, ped, is_host, last_impact, now) };
            }
        } else {
            unsafe { self.cleanup_prompts_and_markers(hook) };
        }

        if is_host {
            if self.paused_local_flow {
                if let Some(set_flow) = hook.set_flow_running {
                    unsafe { set_flow(1) };
                }
                self.paused_local_flow = false;
            }
            self.release_held_saves(hook);
            self.was_in_mission = false;
            self.shown_objective.clear();
            self.last_reward_seq = None;
            if self.waypoint_blip > 0 {
                unsafe { remove_marker(hook, self.waypoint_blip) };
                self.waypoint_blip = 0;
            }
            self.waypoint_pos = None;
            unsafe {
                self.restore_invincible(hook, ped);
                self.partner.restore(hook, ped);
                self.step_revive(hook, shared, cfg, ped, peers, &status.name, self.cutscene.is_active(), now);
            }
            self.rally.reset();
            self.pending_board_until = None;

            if now < self.next_host_poll {
                return;
            }
            self.next_host_poll = now + STORY_POLL_EVERY;

            let in_mission = if let Some(get_flow) = hook.get_flow_state {
                let mut flow = VhFlow::default();
                unsafe { get_flow(&mut flow) != 0 && flow.running != 0 && flow.ticking == 0 }
            } else {
                false
            };
            let objective = unsafe { read_hud_objective(hook) };
            let cine = unsafe { has_native(hook, id::IS_CINEMATIC_CAM_RENDERING) }
                && (unsafe { cell(hook, id::IS_CINEMATIC_CAM_RENDERING, &[]) } & 0xFF != 0);
            let faded = unsafe { has_native(hook, id::IS_SCREEN_FADED_OUT) }
                && (unsafe { cell(hook, id::IS_SCREEN_FADED_OUT, &[]) } & 0xFF != 0);
            let fading_out = unsafe { has_native(hook, id::IS_SCREEN_FADING_OUT) }
                && (unsafe { cell(hook, id::IS_SCREEN_FADING_OUT, &[]) } & 0xFF != 0);

            let conv = unsafe { has_native(hook, id::IS_ANY_CONVERSATION_PLAYING) }
                && (unsafe { cell(hook, id::IS_ANY_CONVERSATION_PLAYING, &[0]) } & 0xFF != 0);
            let speech = ped.valid()
                && unsafe { has_native(hook, id::IS_SCRIPTED_SPEECH_PLAYING) }
                && (unsafe { cell(hook, id::IS_SCRIPTED_SPEECH_PLAYING, &ped.cells()) } & 0xFF != 0);
            if let Some(sub_count) = hook.hud_subtitle_count {
                let count = unsafe { sub_count() };
                if count >= 0 {
                    if let Some(prev) = self.last_subtitle_count
                        && count > prev
                    {
                        self.subtitle_until = Some(now + SUBTITLE_HOLD);
                    }
                    self.last_subtitle_count = Some(count);
                }
            }
            let dialogue = conv || speech || self.subtitle_until.is_some_and(|t| now < t);

            let scripted_cam = unsafe { has_native(hook, id::IS_GAMEPLAY_CAM_RENDERING) }
                && (unsafe { cell(hook, id::IS_GAMEPLAY_CAM_RENDERING, &[]) } & 0xFF == 0)
                && (in_mission || dialogue || faded || fading_out);

            let reading = self.cutscene.update(cine || scripted_cam, faded, false, shared.manual_cutscene(), now);
            if reading.changed {
                log_line(
                    hook,
                    if reading.active {
                        "story: cutscene started"
                    } else {
                        "story: cutscene ended"
                    },
                );
            }

            let (pos, hdg, ride, hm, hw, ha, rs) = if ped.valid() {
                let p = unsafe { coords(hook, ped) };
                let h = unsafe { heading(hook, ped) };
                let in_car = unsafe { vehicle_in(hook, ped) };
                let r = in_car.map(|car| {
                    let m = unsafe { cell(hook, id::GET_ENTITY_MODEL, &car.cells()) };
                    let vp = unsafe { coords(hook, car) };
                    let vh = unsafe { heading(hook, car) };
                    let mp = unsafe { max_passengers(hook, car) };
                    let occ = unsafe { occupied_passenger_mask(hook, car, mp) };
                    HostRide { m, p: vp, h: vh, mp, occ }
                });
                let model = unsafe { cell(hook, id::GET_ENTITY_MODEL, &ped.cells()) };
                let weapon = unsafe { weapon_of(hook, ped) };
                let ammo = unsafe { read_weapon_ammo(hook, ped, weapon) }.map(|(_, tot)| tot).unwrap_or(0);
                let radio = if in_car.is_some() { unsafe { read_radio(hook) } } else { 0 };
                (p, h, r, model, weapon, ammo, radio)
            } else {
                ([0.0; 3], 0.0, None, 0, 0, 0, 0)
            };

            let wallet = unsafe { read_wallet(hook) };
            let _ = self.cash.observe(wallet, now);
            let (rew_seq, rew_amt) = if cfg.story_share_rewards {
                self.cash.current(now)
            } else {
                (0, 0)
            };
            let wp = unsafe { read_waypoint(hook) };

            let mut st = StoryState {
                r: "host".into(),
                m: in_mission,
                c: reading.active,
                f: faded,
                d: dialogue,
                o: objective,
                p: pos,
                h: hdg,
                cv: reading.seq,
                s: status.stream_active,
                sp: cfg.effective_stream_port(),
                ad: false,
                v: ride,
                wp,
                rs,
                hm,
                hw,
                ha,
                rew_seq,
                rew_amt,
            };
            let mode = story::desired_stream_mode(cfg, &st);
            st.ad = mode == StreamMode::DialogueAudioOnly;
            HOST_STREAM_MODE.store(mode as u8, Ordering::Relaxed);
            shared.set_local_story(Some(st.clone()));
            if status.story_in_mission != st.m
                || status.story_in_cutscene != st.c
                || status.story_objective != st.o
            {
                shared.update(|s| {
                    s.story_in_mission = st.m;
                    s.story_in_cutscene = st.c;
                    s.story_objective = st.o.clone();
                });
            }
            return;
        }

        if is_client {
            HOST_STREAM_MODE.store(StreamMode::Off as u8, Ordering::Relaxed);
            shared.set_manual_cutscene(false);
            shared.set_local_story(None);
            self.last_subtitle_count = None;
            self.subtitle_until = None;
            self.cash.reset();

            if !self.paused_local_flow && now >= self.next_flow_try {
                self.next_flow_try = now + FLOW_RETRY_EVERY;
                if let Some(set_flow) = hook.set_flow_running
                    && unsafe { set_flow(0) } != 0
                {
                    self.paused_local_flow = true;
                    log_line(hook, "story: paused local story flow (following host)");
                }
            }
            if self.paused_local_flow && now >= self.next_save_hold {
                self.next_save_hold = now + Duration::from_secs(1);
                if let Some(hold_saves) = hook.hold_game_saves {
                    let bits = unsafe { hold_saves(2500) };
                    if bits != u32::MAX {
                        self.held_saves_mask |= bits;
                    }
                }
            }

            let Some(st) = shared.story() else {
                if !self.shown_objective.is_empty() {
                    unsafe { clear_hud_objective(hook) };
                    self.shown_objective.clear();
                }
                unsafe {
                    self.restore_invincible(hook, ped);
                    self.partner.restore(hook, ped);
                    self.clear_revive_prompt(hook);
                }
                self.pending_board_until = None;
                self.was_in_mission = false;
                return;
            };

            if st.m != self.was_in_mission {
                let msg = if st.m {
                    "STORY CO-OP: MISSION STARTED"
                } else {
                    "STORY CO-OP: MISSION ENDED"
                };
                unsafe { show_toast(hook, msg, 4.0) };
                self.was_in_mission = st.m;
            }

            if st.o != self.shown_objective {
                if st.o.is_empty() {
                    unsafe { clear_hud_objective(hook) };
                } else {
                    unsafe { set_hud_objective(hook, &st.o) };
                }
                self.shown_objective = st.o.clone();
            }

            if status.story_in_mission != st.m
                || status.story_in_cutscene != st.c
                || status.story_objective != st.o
            {
                shared.update(|s| {
                    s.story_in_mission = st.m;
                    s.story_in_cutscene = st.c;
                    s.story_objective = st.o.clone();
                });
            }

            // Shared GPS waypoint mirror from host.
            if st.wp != self.waypoint_pos {
                self.waypoint_pos = st.wp;
                match st.wp {
                    Some(wp) => {
                        if self.waypoint_blip > 0 {
                            unsafe { move_pos_marker(hook, self.waypoint_blip, wp) };
                        } else {
                            self.waypoint_blip = unsafe {
                                add_pos_marker(hook, wp, VH_MARKER_WAYPOINT, VH_MARKER_COLOUR_GREEN, 1.0)
                            };
                        }
                    }
                    None => {
                        if self.waypoint_blip > 0 {
                            unsafe { remove_marker(hook, self.waypoint_blip) };
                            self.waypoint_blip = 0;
                        }
                    }
                }
            }

            // Shared cash payout (ignore pre-existing seq on join).
            match self.last_reward_seq {
                None => self.last_reward_seq = Some(st.rew_seq),
                Some(prev) if st.rew_seq > prev => {
                    self.last_reward_seq = Some(st.rew_seq);
                    if cfg.story_share_rewards
                        && st.rew_amt > 0
                        && unsafe { add_wallet(hook, st.rew_amt) }
                    {
                        unsafe { show_toast(hook, &format!("CO-OP PAYOUT: +${}", st.rew_amt), 4.0) };
                    }
                }
                Some(_) => {}
            }

            // Weapon & ammo sync (auto during missions when enabled, or manual button).
            let manual_loadout = shared.take_sync_loadout_request();
            if ped.valid()
                && !st.c
                && st.hw != 0
                && (manual_loadout || (cfg.story_share_rewards && st.m))
                && (manual_loadout || now.saturating_duration_since(self.last_weapon_sync) >= Duration::from_secs(3))
            {
                self.last_weapon_sync = now;
                if unsafe { sync_host_weapon_to_client(hook, ped, st.hw, st.ha, manual_loadout) }
                    && manual_loadout
                {
                    unsafe { show_toast(hook, "SYNCED WEAPON FROM HOST", 3.0) };
                }
            }

            // Auto-partner Jason/Lucia swap (only safely on foot, alive, not downed/cutscene).
            let on_foot = ped.valid() && unsafe { vehicle_in(hook, ped) }.is_none();
            let alive = ped.valid() && !unsafe { dead_or_dying(hook, ped) };
            let safe_swap = on_foot && alive && !self.downed.is_downed() && !st.c && !st.f;
            unsafe {
                self.partner.step(
                    hook,
                    spawner,
                    stream,
                    ped,
                    st.hm,
                    cfg.story_auto_partner,
                    safe_swap,
                    now,
                );
            }

            let want_rally = shared.take_rally_request();
            let want_board = shared.take_board_request();
            let host_car = shared.host_uid().and_then(|u| puppets.get(&u)).and_then(|p| p.ride);

            // Sync car radio when riding inside the host's car.
            if let (Some(hcar), Some(my_car)) = (host_car, if ped.valid() { unsafe { vehicle_in(hook, ped) } } else { None })
                && my_car == hcar
                && st.rs != 0
                && st.rs != self.last_radio
            {
                self.last_radio = st.rs;
                unsafe { tune_radio(hook, st.rs) };
            }

            if ped.valid() {
                if want_board {
                    if st.v.is_none() {
                        shared.update(|s| s.note = "Story Co-op: host is not in a vehicle".into());
                    } else if unsafe { try_board_host_car(hook, ped, host_car, &st, shared) } {
                        self.pending_board_until = None;
                    } else {
                        unsafe {
                            place(hook, ped, story::safe_rally_pos(st.p, st.h));
                            set_heading(hook, ped, st.h);
                        }
                        self.pending_board_until = Some(now + BOARD_RETRY_WINDOW);
                    }
                } else if want_rally {
                    if st.v.is_some() {
                        if unsafe { try_board_host_car(hook, ped, host_car, &st, shared) } {
                            self.pending_board_until = None;
                        } else {
                            unsafe {
                                place(hook, ped, story::safe_rally_pos(st.p, st.h));
                                set_heading(hook, ped, st.h);
                            }
                            self.pending_board_until = Some(now + BOARD_RETRY_WINDOW);
                        }
                    } else {
                        unsafe {
                            place(hook, ped, story::safe_rally_pos(st.p, st.h));
                            set_heading(hook, ped, st.h);
                        }
                        self.pending_board_until = None;
                        shared.update(|s| s.note = "Story Co-op: rallied to host".into());
                    }
                } else if let Some(until) = self.pending_board_until {
                    if now <= until && st.v.is_some() {
                        if unsafe { try_board_host_car(hook, ped, host_car, &st, shared) } {
                            self.pending_board_until = None;
                        }
                    } else {
                        self.pending_board_until = None;
                    }
                }

                let my_pos = unsafe { coords(hook, ped) };
                if let Some(target) = self.rally.check(&st, my_pos, cfg.story_auto_rally, now)
                    && !want_rally
                    && !want_board
                {
                    match target {
                        RallyTarget::BoardHostVehicle => {
                            if !unsafe { try_board_host_car(hook, ped, host_car, &st, shared) } {
                                unsafe {
                                    place(hook, ped, story::safe_rally_pos(st.p, st.h));
                                    set_heading(hook, ped, st.h);
                                }
                                self.pending_board_until = Some(now + BOARD_RETRY_WINDOW);
                            }
                        }
                        RallyTarget::Teleport(pos, hdg) => {
                            unsafe {
                                place(hook, ped, pos);
                                set_heading(hook, ped, hdg);
                            }
                            shared.update(|s| s.note = "Story Co-op: rallied to host".into());
                        }
                    }
                }
            }

            unsafe { self.step_revive(hook, shared, cfg, ped, peers, &status.name, st.c || st.f, now) };

            if st.c && cfg.stream_cutscenes {
                if let Some(block) = hook.block_game_input {
                    unsafe { block(VH_BLOCK_KEYBOARD | VH_BLOCK_PAD_NAV | VH_BLOCK_MOUSE) };
                }
                if ped.valid() && !self.cutscene_invincible {
                    let [a, b] = ped.cells();
                    unsafe { call(hook, id::SET_ENTITY_INVINCIBLE, &[a, b, 1]) };
                    self.cutscene_invincible = true;
                }
                unsafe { self.draw_cutscene_overlay(hook, shared, &st) };
            } else if st.f {
                if let Some(block) = hook.block_game_input {
                    unsafe { block(VH_BLOCK_KEYBOARD | VH_BLOCK_PAD_NAV | VH_BLOCK_MOUSE) };
                }
                if ped.valid() && !self.cutscene_invincible {
                    let [a, b] = ped.cells();
                    unsafe { call(hook, id::SET_ENTITY_INVINCIBLE, &[a, b, 1]) };
                    self.cutscene_invincible = true;
                }
                unsafe {
                    rect(hook, 0.0, 0.0, 1.0, 1.0, 0x0507_0CF2);
                    text(hook, "SYNCING WITH HOST...", 0.5, 0.485, 0.024, ink::TEXT, 1);
                }
            } else {
                unsafe { self.restore_invincible(hook, ped) };
            }
            return;
        }

        // Disconnected or Story Co-op disabled: restore local state cleanly.
        HOST_STREAM_MODE.store(StreamMode::Off as u8, Ordering::Relaxed);
        shared.set_manual_cutscene(false);
        let _ = shared.take_rally_request();
        let _ = shared.take_board_request();
        let _ = shared.take_sync_loadout_request();
        shared.set_local_story(None);
        self.release_held_saves(hook);
        if self.paused_local_flow {
            if let Some(set_flow) = hook.set_flow_running {
                unsafe { set_flow(1) };
            }
            self.paused_local_flow = false;
        }
        if !self.shown_objective.is_empty() {
            unsafe { clear_hud_objective(hook) };
            self.shown_objective.clear();
        }
        unsafe {
            self.restore_invincible(hook, ped);
            self.partner.restore(hook, ped);
            self.cleanup_prompts_and_markers(hook);
        }
        self.downed.reset();
        self.downed_secs_left = 0;
        self.cash.reset();
        self.last_reward_seq = None;
        self.last_radio = 0;
        self.rally.reset();
        self.pending_board_until = None;
        self.was_in_mission = false;
        self.last_subtitle_count = None;
        self.subtitle_until = None;
        if status.story_in_mission || status.story_in_cutscene || !status.story_objective.is_empty() {
            shared.update(|s| {
                s.story_in_mission = false;
                s.story_in_cutscene = false;
                s.story_objective.clear();
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_world_overlays(
        &self,
        hook: &Hook,
        shared: &Shared,
        cfg: &Config,
        ped: Entity,
        peers: &[(String, Peer)],
        now: Instant,
    ) {
        let status = shared.status();
        if !status.connected {
            return;
        }
        let in_cutscene = status.role == "client" && status.story_in_cutscene && cfg.stream_cutscenes;
        if in_cutscene {
            return;
        }
        let my_pos = if ped.valid() { unsafe { coords(hook, ped) } } else { [0.0; 3] };
        let host_uid = shared.host_uid();

        if cfg.story_nametags {
            for (uid, peer) in peers {
                let head = [peer.p[0], peer.p[1], peer.p[2] + 1.05];
                let Some((sx, sy)) = (unsafe { screen_coord(hook, head) }) else { continue };
                let dist = apart(my_pos, peer.p);
                if dist > 250.0 {
                    continue;
                }
                let badge = if peer.pf & PF_DOWNED != 0 {
                    "DOWNED"
                } else if peer.vehicle.is_some() {
                    "IN CAR"
                } else if host_uid.as_deref() == Some(uid.as_str()) {
                    "HOST"
                } else {
                    ""
                };
                let label = if badge.is_empty() {
                    format!("{}  {:.0}m", peer.name, dist)
                } else {
                    format!("{} [{}] {:.0}m", peer.name, badge, dist)
                };
                let tint = if peer.pf & PF_DOWNED != 0 {
                    ink::BAD
                } else if host_uid.as_deref() == Some(uid.as_str()) {
                    ink::ACCENT
                } else {
                    ink::TEXT
                };
                let w = 0.11;
                let x = (sx - w * 0.5).clamp(0.01, 0.99 - w);
                let y = (sy - 0.032).clamp(0.06, 0.92);
                let hp_frac = (peer.hp.clamp(0, 200) as f32) / 200.0;
                unsafe {
                    rect(hook, x, y, w, 0.025, 0x080B_12B8);
                    text(hook, &label, x + w * 0.5, y + 0.002, 0.011, tint, 1);
                    rect(hook, x + 0.006, y + 0.019, w - 0.012, 0.003, 0x1E25_33EE);
                    let bar_col = if peer.pf & PF_DOWNED != 0 {
                        ink::BAD
                    } else if hp_frac > 0.4 {
                        ink::OK
                    } else {
                        ink::WARN
                    };
                    rect(hook, x + 0.006, y + 0.019, (w - 0.012) * hp_frac, 0.003, bar_col);
                }
            }

            for ping in &self.pings {
                if now >= ping.until {
                    continue;
                }
                let spot = [ping.p[0], ping.p[1], ping.p[2] + 0.9];
                let Some((sx, sy)) = (unsafe { screen_coord(hook, spot) }) else { continue };
                let dist = apart(my_pos, ping.p);
                let (tag, col) = match ping.kind {
                    PING_ENEMY => ("ENEMY", ink::BAD),
                    PING_VEHICLE => ("VEHICLE", ink::WARN),
                    _ => ("PING", ink::ACCENT),
                };
                let line = format!("{tag} {:.0}m ({})", dist, ping.name);
                let w = 0.095;
                let x = (sx - w * 0.5).clamp(0.01, 0.99 - w);
                let y = (sy - 0.018).clamp(0.06, 0.92);
                unsafe {
                    rect(hook, x, y, w, 0.020, 0x080B_12C8);
                    rect(hook, x, y, w, 0.002, col);
                    text(hook, &line, x + w * 0.5, y + 0.004, 0.010, col, 1);
                }
            }
        }

        if self.downed.is_downed() {
            unsafe {
                rect(hook, 0.30, 0.72, 0.40, 0.085, 0x1A09_0BE0);
                rect(hook, 0.30, 0.72, 0.40, 0.003, ink::BAD);
                text(
                    hook,
                    &format!("DOWNED  -  BLEEDOUT IN {}s", self.downed_secs_left),
                    0.5,
                    0.735,
                    0.020,
                    ink::BAD,
                    1,
                );
                text(hook, "WAIT FOR REVIVE   |   [BACKSPACE] GIVE UP", 0.5, 0.772, 0.012, ink::TEXT, 1);
            }
        } else if !self.revive_target_name.is_empty() && self.revive_prompt <= 0 {
            unsafe {
                rect(hook, 0.36, 0.80, 0.28, 0.040, 0x080B_12D8);
                rect(hook, 0.36, 0.80, 0.003, 0.040, ink::OK);
                text(
                    hook,
                    &format!("[E / A] REVIVE {}", self.revive_target_name),
                    0.5,
                    0.812,
                    0.014,
                    ink::TEXT,
                    1,
                );
            }
        }
    }

    unsafe fn restore_invincible(&mut self, hook: &Hook, ped: Entity) {
        if self.cutscene_invincible {
            if ped.valid() {
                let [a, b] = ped.cells();
                unsafe { call(hook, id::SET_ENTITY_INVINCIBLE, &[a, b, 0]) };
            }
            self.cutscene_invincible = false;
        }
    }

    unsafe fn draw_cutscene_overlay(&mut self, hook: &Hook, shared: &Shared, st: &StoryState) {
        if let Some(frame) = shared.take_video_frame_if_newer(self.cutscene_seq_drawn) {
            if let (Some(create_tex), Some(set_tex)) = (hook.create_texture_from_pixels, hook.set_texture_pixels) {
                let w = frame.width as i32;
                let h = frame.height as i32;
                if w > 0 && h > 0 && frame.bgra.len() == (frame.width * frame.height) as usize {
                    if self.cutscene_tex < 0 {
                        self.cutscene_tex = unsafe { create_tex(frame.bgra.as_ptr(), w, h) };
                    } else if unsafe { set_tex(self.cutscene_tex, frame.bgra.as_ptr(), w, h) } == 0 {
                        self.cutscene_tex = unsafe { create_tex(frame.bgra.as_ptr(), w, h) };
                    }
                }
                self.cutscene_seq_drawn = frame.seq;
            } else if !self.warned_no_tex {
                log_line(
                    hook,
                    "story: ViceHook 0.14.2+ texture exports unavailable; showing cutscene banner",
                );
                self.warned_no_tex = true;
            }
        }

        if self.cutscene_tex >= 0
            && shared.video_fresh(VIDEO_FRESH_WINDOW)
            && let Some(draw_img) = hook.draw_image
        {
            unsafe { draw_img(self.cutscene_tex, 0.0, 0.0, 1.0, 1.0, 1.0) };
        } else {
            unsafe {
                rect(hook, 0.0, 0.0, 1.0, 1.0, 0x0507_0CE6);
                rect(hook, 0.25, 0.42, 0.50, 0.16, 0x0D12_1CF2);
                rect(hook, 0.25, 0.42, 0.50, 0.002, ink::ACCENT);
                text(hook, "HOST IS IN A CUTSCENE - STREAMING...", 0.5, 0.468, 0.024, ink::TEXT, 1);
                let sub = if !st.s {
                    "Waiting for host stream server..."
                } else {
                    "Connecting to host video stream..."
                };
                text(hook, sub, 0.5, 0.515, 0.015, ink::DIM, 1);
            }
        }

        if HUD.load(Ordering::Relaxed) {
            unsafe {
                rect(hook, 0.805, 0.014, 0.180, 0.030, 0x080B_12B8);
                rect(hook, 0.805, 0.014, 0.003, 0.030, ink::ACCENT);
                text(hook, "HOST CUTSCENE", 0.898, 0.021, 0.014, ink::TEXT, 1);
            }
        }
    }
}

/// Attempts to place the local client ped into a passenger seat that is free
/// on both the host and local client. Returns `false` if the host car is not streamed yet.
unsafe fn try_board_host_car(
    hook: &Hook,
    ped: Entity,
    host_car: Option<Entity>,
    st: &StoryState,
    shared: &Shared,
) -> bool {
    let Some(car) = host_car else { return false };
    if !unsafe { exists(hook, car) } {
        return false;
    }
    let host_occ = st.v.as_ref().map(|v| v.occ).unwrap_or(0);
    let mp = st.v.as_ref().map(|v| v.mp).unwrap_or(0).max(unsafe { max_passengers(hook, car) }).max(3);
    if let Some(seat) = story::first_free_shared_seat(host_occ, mp, |s| unsafe { seat_free(hook, car, s) }) {
        unsafe { warp_into(hook, ped, car, seat) };
        shared.update(|s| s.note = "Story Co-op: boarded host vehicle".into());
    } else {
        unsafe {
            place(hook, ped, story::safe_rally_pos(st.p, st.h));
            set_heading(hook, ped, st.h);
        }
        shared.update(|s| s.note = "Story Co-op: host vehicle full, rallied beside host".into());
    }
    true
}

struct StreamListenerHandle {
    port: u16,
    stop: Arc<AtomicBool>,
    hub: Arc<stream::StreamHub>,
    code: Arc<Mutex<String>>,
    failed: Arc<AtomicBool>,
    error: Arc<Mutex<String>>,
}

impl StreamListenerHandle {
    fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.hub.close_all();
    }
}

fn media_host_thread(shared: Arc<Shared>, live: Arc<Live>, log: net::Log) {
    let mut listener: Option<StreamListenerHandle> = None;
    let mut next_bind_try = Instant::now();
    let mut capturer: Option<(u32, u32, capture::ScreenCapturer)> = None;
    let mut encoder: Option<(u32, u32, u8, codec::VideoEncoder)> = None;
    let mut audio_cap: Option<audio::AudioCapturer> = None;
    let mut pcm_buf: Vec<i16> = Vec::new();
    let mut video_seq = 0u32;
    let mut audio_seq = 0u32;
    let mut last_mode = StreamMode::Off;
    let mut last_frame_at = Instant::now();
    let started = Instant::now();
    let mut warned_capture = false;
    let mut warned_audio = false;
    let mut was_host = false;
    let mut last_status: (bool, usize, String) = (false, 0, String::new());

    while !STOP_MEDIA.load(Ordering::Relaxed) {
        let cfg = live.config();
        let status = shared.status();
        let is_host_role = status.enabled && status.role == "host";
        let want_server = cfg.story_coop
            && is_host_role
            && (cfg.stream_cutscenes || cfg.stream_dialogue_audio);
        let want_port = cfg.effective_stream_port();

        if !want_server {
            if let Some(old) = listener.take() {
                old.shutdown();
            }
            capturer = None;
            encoder = None;
            audio_cap = None;
            pcm_buf.clear();
            last_mode = StreamMode::Off;
            warned_capture = false;
            warned_audio = false;
            if was_host {
                was_host = false;
                if status.role != "client" {
                    shared.update(|s| {
                        s.stream_active = false;
                        s.stream_viewers = 0;
                        s.stream_status.clear();
                    });
                }
                last_status = (false, 0, String::new());
            }
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }

        was_host = true;
        let restart = listener
            .as_ref()
            .is_some_and(|old| old.port != want_port || old.failed.load(Ordering::Relaxed));
        if restart
            && let Some(old) = listener.take()
        {
            old.shutdown();
        }
        if listener.is_none() && Instant::now() >= next_bind_try {
            let stop = Arc::new(AtomicBool::new(false));
            let hub = Arc::new(stream::StreamHub::new());
            let code = Arc::new(Mutex::new(status.code.clone()));
            let failed = Arc::new(AtomicBool::new(false));
            let error = Arc::new(Mutex::new(String::new()));
            let (s_stop, s_hub, s_code, s_failed, s_err, s_log) = (
                Arc::clone(&stop),
                Arc::clone(&hub),
                Arc::clone(&code),
                Arc::clone(&failed),
                Arc::clone(&error),
                Arc::clone(&log),
            );
            let _ = std::thread::Builder::new()
                .name("vicelan-stream-srv".into())
                .spawn(move || {
                    if let Err(why) = stream::serve_stream(want_port, s_code, s_hub, s_stop, Arc::clone(&s_log)) {
                        (s_log)(&format!("stream: {why}"));
                        if let Ok(mut e) = s_err.lock() {
                            *e = why;
                        }
                        s_failed.store(true, Ordering::Relaxed);
                    }
                });
            listener = Some(StreamListenerHandle {
                port: want_port,
                stop,
                hub,
                code,
                failed,
                error,
            });
            next_bind_try = Instant::now() + STREAM_BIND_RETRY;
        }

        if let Some(l) = &listener
            && !status.code.is_empty()
            && let Ok(mut guard) = l.code.lock()
            && *guard != status.code
        {
            *guard = status.code.clone();
        }

        let (server_up, viewers, err_text) = match &listener {
            Some(l) => (
                !l.failed.load(Ordering::Relaxed),
                l.hub.viewer_count(),
                l.error.lock().map(|e| e.clone()).unwrap_or_default(),
            ),
            None => (false, 0, String::new()),
        };
        let mode = if server_up {
            StreamMode::from_u8(HOST_STREAM_MODE.load(Ordering::Relaxed))
        } else {
            StreamMode::Off
        };

        if let Some(l) = &listener
            && server_up
            && viewers > 0
            && mode != StreamMode::Off
        {
            if mode != last_mode {
                l.hub.broadcast_state(mode as u8);
                if mode == StreamMode::CutsceneVideoAudio {
                    l.hub.request_keyframe();
                    last_frame_at = Instant::now().checked_sub(Duration::from_secs(1)).unwrap_or_else(Instant::now);
                }
                last_mode = mode;
            }

            if mode == StreamMode::CutsceneVideoAudio {
                let (w, h, fps, q) = cfg.stream_quality.params();
                if capturer.as_ref().is_none_or(|(cw, ch, _)| *cw != w || *ch != h) {
                    let resized = if let Some((cw, ch, cap)) = capturer.as_mut() {
                        if cap.resize(w, h).is_ok() {
                            *cw = w;
                            *ch = h;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if !resized {
                        capturer = None;
                    }
                    if capturer.is_none() {
                        match capture::ScreenCapturer::new(w, h) {
                            Ok(cap) => {
                                (log)(&format!("stream: screen capturer ready ({w}x{h}, {})", cap.backend_name()));
                                capturer = Some((w, h, cap));
                                warned_capture = false;
                            }
                            Err(why) if !warned_capture => {
                                (log)(&format!("stream: screen capturer unavailable: {why}"));
                                warned_capture = true;
                            }
                            Err(_) => {}
                        }
                    }
                }
                match encoder.as_mut() {
                    Some((ew, eh, eq, enc)) if *ew != w || *eh != h || *eq != q => {
                        enc.reconfigure(w, h, q);
                        *ew = w;
                        *eh = h;
                        *eq = q;
                        l.hub.request_keyframe();
                    }
                    None => {
                        encoder = Some((w, h, q, codec::VideoEncoder::new(w, h, q)));
                    }
                    _ => {}
                }

                let frame_every = Duration::from_millis((1000 / fps.max(1)) as u64);
                if last_frame_at.elapsed() >= frame_every {
                    last_frame_at = Instant::now();
                    if let (Some((_, _, cap)), Some((_, _, _, enc))) = (capturer.as_mut(), encoder.as_mut())
                        && let Some(bgra) = cap.capture()
                    {
                        let force_kf = l.hub.take_keyframe_request();
                        if let Ok(pkt) = enc.encode(bgra, force_kf) {
                            video_seq = video_seq.wrapping_add(1);
                            let ts = started.elapsed().as_millis() as u32;
                            l.hub.broadcast_video(video_seq, ts, pkt);
                        }
                    }
                }
            } else {
                capturer = None;
                encoder = None;
            }

            if audio_cap.is_none() {
                match audio::AudioCapturer::new() {
                    Ok(cap) => {
                        (log)(&format!("stream: audio capturer ready ({})", cap.mode_name()));
                        audio_cap = Some(cap);
                        warned_audio = false;
                    }
                    Err(why) if !warned_audio => {
                        (log)(&format!("stream: audio capturer unavailable: {why}"));
                        warned_audio = true;
                    }
                    Err(_) => {}
                }
            }
            if let Some(ac) = audio_cap.as_mut() {
                if ac.read_pcm(&mut pcm_buf).is_err() {
                    audio_cap = None;
                    pcm_buf.clear();
                } else {
                    while pcm_buf.len() >= AUDIO_CHUNK_SAMPLES {
                        let chunk: Vec<i16> = pcm_buf.drain(..AUDIO_CHUNK_SAMPLES).collect();
                        let pkt = codec::encode_adpcm(&chunk, codec::AUDIO_CHANNELS, codec::AUDIO_SAMPLE_RATE);
                        audio_seq = audio_seq.wrapping_add(1);
                        let ts = started.elapsed().as_millis() as u32;
                        l.hub.broadcast_audio(audio_seq, ts, pkt);
                    }
                    if pcm_buf.len() > AUDIO_CHUNK_SAMPLES * 8 {
                        let drop_n = pcm_buf.len() - AUDIO_CHUNK_SAMPLES * 2;
                        pcm_buf.drain(..drop_n);
                    }
                }
            }

            let state_text = match mode {
                StreamMode::CutsceneVideoAudio => format!("streaming video+audio ({viewers})"),
                StreamMode::DialogueAudioOnly => format!("streaming dialogue audio ({viewers})"),
                StreamMode::Off => format!("ready ({viewers})"),
            };
            let next_status = (server_up, viewers, state_text);
            if next_status != last_status {
                last_status = next_status.clone();
                shared.update(|s| {
                    s.stream_active = next_status.0;
                    s.stream_viewers = next_status.1;
                    s.stream_status = next_status.2;
                });
            }
            std::thread::sleep(Duration::from_millis(8));
        } else {
            if last_mode != StreamMode::Off {
                if let Some(l) = &listener {
                    l.hub.broadcast_state(StreamMode::Off as u8);
                }
                last_mode = StreamMode::Off;
            }
            capturer = None;
            encoder = None;
            audio_cap = None;
            pcm_buf.clear();
            warned_capture = false;
            warned_audio = false;

            let state_text = if !server_up {
                if err_text.is_empty() { "starting...".into() } else { err_text }
            } else if viewers > 0 {
                format!("idle ({viewers} connected)")
            } else {
                format!("ready (:{want_port})")
            };
            let next_status = (server_up, viewers, state_text);
            if next_status != last_status {
                last_status = next_status.clone();
                shared.update(|s| {
                    s.stream_active = next_status.0;
                    s.stream_viewers = next_status.1;
                    s.stream_status = next_status.2;
                });
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    if let Some(old) = listener.take() {
        old.shutdown();
    }
}

fn media_client_thread(shared: Arc<Shared>, live: Arc<Live>, log: net::Log) {
    use std::cell::{Cell, RefCell};

    let mut was_client = false;
    let mut next_connect = Instant::now();
    let mut last_status: (bool, String) = (false, String::new());
    let mut muter = audio::LocalAudioMute::new();

    while !STOP_MEDIA.load(Ordering::Relaxed) {
        let cfg = live.config();
        let status = shared.status();
        let active_client = cfg.story_coop
            && status.connected
            && status.role == "client"
            && (cfg.stream_cutscenes || cfg.stream_dialogue_audio);

        if !active_client {
            muter.set_muted(false);
            shared.clear_video_frame();
            if was_client {
                was_client = false;
                if status.role != "host" {
                    shared.update(|s| {
                        s.stream_active = false;
                        s.stream_status.clear();
                    });
                }
                last_status = (false, String::new());
            }
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }

        was_client = true;
        let story = shared.story();
        if let Some(st) = story
            && st.s
        {
            let target_host = if !cfg.join_addr.trim().is_empty() {
                cfg.join_addr.as_str()
            } else {
                status.server.as_str()
            };
            let code = if !status.code.is_empty() {
                status.code.as_str()
            } else {
                cfg.join_code.as_str()
            };
            if let Some(addr) = stream::stream_addr(target_host, st.sp)
                && Instant::now() >= next_connect
            {
                shared.update(|s| {
                    s.stream_active = false;
                    s.stream_status = "connecting...".into();
                });

                let mut decoder = codec::VideoDecoder::new();
                let mut player: Option<audio::AudioPlayer> = None;
                let mut warned_audio = false;
                let remote_mode = Cell::new(StreamMode::Off as u8);
                let muter_cell = RefCell::new(muter);

                let res = stream::connect_and_receive(
                    &addr,
                    code,
                    || {
                        if STOP_MEDIA.load(Ordering::Relaxed) {
                            return true;
                        }
                        let c = live.config();
                        let s = shared.status();
                        let keep = c.story_coop
                            && s.connected
                            && s.role == "client"
                            && (c.stream_cutscenes || c.stream_dialogue_audio)
                            && shared.story().is_some_and(|st| st.s);
                        let mode = StreamMode::from_u8(remote_mode.get());
                        muter_cell.borrow_mut().set_muted(
                            keep
                                && mode == StreamMode::CutsceneVideoAudio
                                && c.stream_cutscenes
                                && c.story_mute_client,
                        );
                        !keep
                    },
                    |_seq, _ts, payload| {
                        if !live.config().stream_cutscenes {
                            return;
                        }
                        if let Ok((w, h, bgra)) = decoder.decode(payload) {
                            shared.set_video_frame(w, h, bgra);
                        }
                    },
                    |_seq, _ts, payload| {
                        let c = live.config();
                        let allow = match StreamMode::from_u8(remote_mode.get()) {
                            StreamMode::CutsceneVideoAudio => c.stream_cutscenes,
                            StreamMode::DialogueAudioOnly => c.stream_dialogue_audio,
                            StreamMode::Off => c.stream_cutscenes || c.stream_dialogue_audio,
                        };
                        if !allow {
                            return;
                        }
                        if let Ok((_rate, _ch, pcm)) = codec::decode_adpcm(payload) {
                            if player.is_none() {
                                match audio::AudioPlayer::new() {
                                    Ok(p) => {
                                        player = Some(p);
                                        warned_audio = false;
                                    }
                                    Err(why) if !warned_audio => {
                                        (log)(&format!("stream: audio player unavailable: {why}"));
                                        warned_audio = true;
                                    }
                                    Err(_) => {}
                                }
                            }
                            if let Some(p) = player.as_mut()
                                && p.write_pcm(&pcm).is_err()
                            {
                                player = None;
                            }
                        }
                    },
                    |raw| {
                        remote_mode.set(raw);
                        let mode = StreamMode::from_u8(raw);
                        let c = live.config();
                        muter_cell.borrow_mut().set_muted(
                            mode == StreamMode::CutsceneVideoAudio
                                && c.stream_cutscenes
                                && c.story_mute_client,
                        );
                        let label = match mode {
                            StreamMode::CutsceneVideoAudio => "receiving video+audio",
                            StreamMode::DialogueAudioOnly => "receiving dialogue audio",
                            StreamMode::Off => "connected (idle)",
                        };
                        shared.update(|s| {
                            s.stream_active = true;
                            s.stream_status = label.into();
                        });
                    },
                );

                muter = muter_cell.into_inner();
                muter.set_muted(false);
                drop(player);
                shared.clear_video_frame();
                last_status = (false, String::new());
                if let Err(why) = res {
                    (log)(&format!("stream: disconnected ({why})"));
                    let retry_text = format!("retry: {}", clip(&why, 32));
                    last_status = (false, retry_text.clone());
                    shared.update(|s| {
                        s.stream_active = false;
                        s.stream_status = retry_text;
                    });
                    next_connect = Instant::now() + STREAM_CONNECT_RETRY;
                }
            } else {
                std::thread::sleep(Duration::from_millis(200));
            }
        } else {
            muter.set_muted(false);
            let next_status = (false, "waiting for host".to_string());
            if next_status != last_status {
                last_status = next_status.clone();
                shared.update(|s| {
                    s.stream_active = next_status.0;
                    s.stream_status = next_status.1;
                });
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    muter.set_muted(false);
}

// ---- The world one player owns ---------------------------------------------
//
// The host's game owns the clock, the sky and the police, and sends them with
// its packets; every other client applies them here (`follow`).  The game then
// spawns its own traffic and its own patrols around each player from the same
// inputs, which is as close to one shared world as a guest script can get: the
// story, the missions and each client's saved progress stay its own.

/// How far the host's clock may drift before a client pulls its own back, in
/// game minutes.  Both sides run the clock themselves.
const CLOCK_SLACK: i32 = 5;
/// How often the wanted level and the weather may be corrected: they rebuild
/// game state, so not every frame.
const WORLD_EVERY: Duration = Duration::from_secs(1);

/// What the host's world last made this client do.
struct Applied {
    weather: u32,
    wanted: i32,
    next: Instant,
}

impl Applied {
    fn new() -> Applied {
        Applied { weather: 0, wanted: -1, next: Instant::now() }
    }
}

/// The world this game has, as the host sends it.
unsafe fn world_of(hook: &Hook, ped: Entity) -> World {
    let hour = unsafe { cell(hook, id::GET_CLOCK_HOURS, &[]) } as u32 as i32;
    let minute = unsafe { cell(hook, id::GET_CLOCK_MINUTES, &[]) } as u32 as i32;
    let weather = unsafe { cell(hook, id::GET_NEXT_WEATHER_TYPE_HASH_NAME, &[]) } as u32;
    let wanted = if ped.valid() {
        let [a, b] = ped.cells();
        (unsafe { cell(hook, id::GET_PLAYER_WANTED_LEVEL, &[a, b]) }) as u32 as i32
    } else {
        0
    };
    World::at(hour, minute, weather, wanted)
}

/// Copies the host's world into this game, when this is a client.  The host
/// itself returns at once: its world is the one being copied.
unsafe fn follow(hook: &Hook, shared: &Shared, cfg: &Config, ped: Entity, applied: &mut Applied, now: Instant) {
    if shared.status().role != "client" {
        return;
    }
    let Some(world) = shared.world() else { return };
    let here = [
        unsafe { cell(hook, id::GET_CLOCK_HOURS, &[]) } as u32 as i32,
        unsafe { cell(hook, id::GET_CLOCK_MINUTES, &[]) } as u32 as i32,
    ];
    let slack = if cfg.story_coop { 2 } else { CLOCK_SLACK };
    if clock_apart(here, world.tm) > slack {
        unsafe {
            call(
                hook,
                id::SET_CLOCK_TIME,
                &[world.tm[0] as u64, world.tm[1] as u64, 0, 0],
            );
        }
    }
    if now < applied.next {
        return;
    }
    applied.next = now + WORLD_EVERY;
    if world.wt != 0 && world.wt != applied.weather {
        unsafe {
            call(
                hook,
                id::SET_WEATHER_TYPE,
                &[u64::from(world.wt), 1, 0, 1, 0, 0, 0],
            );
        }
        applied.weather = world.wt;
    }
    if ped.valid() && world.wl != applied.wanted {
        let [a, b] = ped.cells();
        unsafe {
            call(hook, id::CLEAR_PLAYER_WANTED_LEVEL, &[a, b]);
            if world.wl > 0 {
                call(hook, id::VI_RAISE_PLAYER_WANTED_LEVEL, &[a, b, world.wl as u64]);
            }
        }
        applied.wanted = world.wl;
    }
}

/// Game minutes between two times of day, the short way round.
fn clock_apart(a: [i32; 2], b: [i32; 2]) -> i32 {
    let minutes = |t: [i32; 2]| (t[0].rem_euclid(24) * 60 + t[1].rem_euclid(60)) % 1440;
    let d = (minutes(a) - minutes(b)).rem_euclid(1440);
    d.min(1440 - d)
}

/// The shortest way round from one heading to another, in radians.
/// The overlay's palette.  ViceHook takes colours as `0xRRGGBBAA` -- red in
/// the top byte, alpha in the bottom -- so every box this mod draws is one of
/// these, and none of them is written the other way round.
mod ink {
    pub const GLASS: u32 = 0x080B12CC;
    /// Hairlines, and the row under the cursor.
    pub const LINE: u32 = 0xFFFFFF18;
    /// The house blue, for names, headings and the selected row's bar.
    pub const ACCENT: u32 = 0x4C9DFFFF;
    pub const TEXT: u32 = 0xE9EEF7FF;
    pub const DIM: u32 = 0x98A2B4FF;
    pub const MUTED: u32 = 0x5E6980FF;
    pub const OK: u32 = 0x54D68AFF;
    pub const WARN: u32 = 0xFFB65CFF;
    pub const BAD: u32 = 0xFF6E6EFF;
}

// ---- The menu ----------------------------------------------------------------
//
// [`crate::menu`] is the whole menu; this is where it meets the game: the keys
// ViceHook heard, the actions carried out, the keyboard kept from the game
// while it is open, and its boxes and text painted.

struct PadMenuState {
    prev_buttons: u16,
    repeat_btn: u16,
    next_repeat: Instant,
    linger: bool,
}

impl PadMenuState {
    fn new() -> PadMenuState {
        PadMenuState {
            prev_buttons: 0,
            repeat_btn: 0,
            next_repeat: Instant::now(),
            linger: false,
        }
    }

    fn poll(
        &mut self,
        hook: &Hook,
        shared: &Shared,
        menu_open: bool,
        menu_vk: u32,
        now: Instant,
    ) -> (Vec<crate::menu::Input>, bool) {
        let mut inputs = Vec::new();
        let Some(get_pad) = hook.get_pad_state else {
            self.prev_buttons = 0;
            self.linger = false;
            return (inputs, false);
        };
        let mut pad = VhPad::default();
        if unsafe { get_pad(&mut pad) } == 0 {
            self.prev_buttons = 0;
            self.repeat_btn = 0;
            self.linger = false;
            return (inputs, false);
        }
        let buttons = pad.buttons;
        let pressed = buttons & !self.prev_buttons;
        self.prev_buttons = buttons;

        let push = |out: &mut Vec<crate::menu::Input>, vk: u32, repeat: bool| {
            out.push(crate::menu::Input::Key { vk, ch: None, ctrl: false, shift: false, repeat });
        };

        if !menu_open {
            self.repeat_btn = 0;
            if buttons & PAD_LB != 0 {
                if pressed & PAD_LEFT != 0 {
                    push(&mut inputs, menu_vk, false);
                    self.linger = true;
                } else if pressed & PAD_UP != 0 {
                    let status = shared.status();
                    if status.enabled && status.role == "host" {
                        let on = shared.toggle_manual_cutscene();
                        shared.update(|s| {
                            s.note = if on {
                                "Story Co-op: manual cutscene stream ON".into()
                            } else {
                                "Story Co-op: manual cutscene stream OFF".into()
                            };
                        });
                    } else if status.enabled && status.role == "client" {
                        shared.request_rally();
                    }
                } else if pressed & PAD_DOWN != 0 {
                    let status = shared.status();
                    if status.enabled {
                        shared.request_ping();
                    }
                }
            }
            let keep_block = self.linger && (buttons & (PAD_A | PAD_B | PAD_LEFT | PAD_LB) != 0);
            self.linger = keep_block;
            return (inputs, keep_block);
        }

        // Menu open: D-Pad with repeat, LB/RB tabs, A confirm, B close.
        let nav_map = [
            (PAD_UP, crate::menu::vk::UP),
            (PAD_DOWN, crate::menu::vk::DOWN),
            (PAD_LEFT, crate::menu::vk::LEFT),
            (PAD_RIGHT, crate::menu::vk::RIGHT),
        ];
        let mut active_nav = 0u16;
        for (bit, vk) in nav_map {
            if pressed & bit != 0 {
                push(&mut inputs, vk, false);
                self.repeat_btn = bit;
                self.next_repeat = now + Duration::from_millis(350);
                active_nav = bit;
                break;
            } else if buttons & bit != 0 && self.repeat_btn == bit {
                active_nav = bit;
                if now >= self.next_repeat {
                    push(&mut inputs, vk, true);
                    self.next_repeat = now + Duration::from_millis(110);
                }
                break;
            }
        }
        if active_nav == 0 {
            self.repeat_btn = 0;
        }
        if pressed & PAD_LB != 0 {
            push(&mut inputs, crate::menu::vk::Q, false);
        }
        if pressed & PAD_RB != 0 {
            push(&mut inputs, crate::menu::vk::E, false);
        }
        if pressed & PAD_A != 0 {
            push(&mut inputs, crate::menu::vk::ENTER, false);
            self.linger = true;
        }
        if pressed & PAD_B != 0 {
            push(&mut inputs, crate::menu::vk::ESC, false);
            self.linger = true;
        }
        (inputs, true)
    }
}

unsafe fn menu_frame(
    hook: &Hook,
    shared: &Shared,
    menu: &mut Menu,
    linger: &mut bool,
    pad_menu: &mut PadMenuState,
    started: Instant,
    now: Instant,
) {
    let Some(live) = LIVE.get() else { return };
    let mut cfg = live.config();
    let menu_vk = match crate::config::key_code(&cfg.menu_key) {
        0 => 0x71, // F2
        code => code,
    };
    crate::input::set_menu_key(menu_vk);
    let ms = started.elapsed().as_millis() as u64;
    let status = shared.status();
    let peers: Vec<String> = shared.peers().into_iter().map(|(_, peer)| peer.name).collect();

    let mut events = crate::input::take();
    let (pad_events, pad_blocking) = pad_menu.poll(hook, shared, menu.is_open(), menu_vk, now);
    events.extend(pad_events);

    for key in events {
        let view = View {
            status: &status,
            cfg: &cfg,
            peers: &peers,
            hud: HUD.load(Ordering::Relaxed),
            force_cutscene: shared.manual_cutscene(),
            ms,
        };
        let actions = menu.input(key, &view, menu_vk);
        for action in actions {
            act(shared, live, action);
        }
        cfg = live.config();
    }
    crate::input::set_capture(menu.is_open());

    // The keyboard and controller nav stay ours while the menu is open, and
    // until the buttons that closed it are released.
    let held = [crate::menu::vk::ESC, crate::menu::vk::ENTER, crate::menu::vk::BACK, menu_vk]
        .into_iter()
        .any(crate::input::held);
    let blocking = menu.is_open() || (*linger && held) || pad_blocking;
    *linger = menu.is_open() || (*linger && held);
    if blocking && let Some(block) = hook.block_game_input {
        unsafe { block(VH_BLOCK_KEYBOARD | VH_BLOCK_PAD_NAV) };
    }

    let view = View {
        status: &status,
        cfg: &cfg,
        peers: &peers,
        hud: HUD.load(Ordering::Relaxed),
        force_cutscene: shared.manual_cutscene(),
        ms,
    };
    for item in menu.draw(&view) {
        match item {
            Draw::Rect { x, y, w, h, rgba } => unsafe { rect(hook, x, y, w, h, rgba) },
            Draw::Text { text: line, x, y, size, rgba, align } => unsafe { text(hook, &line, x, y, size, rgba, align) },
        }
    }
}

/// ViceHook input block flags (`blockGameInput`).
const VH_BLOCK_KEYBOARD: u32 = 1;
const VH_BLOCK_PAD_NAV: u32 = 2;
const VH_BLOCK_MOUSE: u32 = 4;

fn act(shared: &Shared, live: &Live, action: Action) {
    match action {
        Action::Host { port, max_players, code } => shared.ask(Command::Host { port, max_players, code }),
        Action::Join { addr, code } => shared.ask(Command::Join { addr, code }),
        Action::Leave => shared.ask(Command::Leave),
        Action::Name(name) => shared.ask(Command::Name(name)),
        Action::Hud(on) => set_ui(shared, on),
        Action::Entities(on) => {
            let mut cfg = live.config();
            cfg.entities = on;
            live.save(&cfg);
        }
        Action::EntMax(n) => {
            let mut cfg = live.config();
            cfg.ent_max = n;
            live.save(&cfg);
        }
        Action::StoryCoop(on) => {
            let mut cfg = live.config();
            cfg.story_coop = on;
            live.save(&cfg);
        }
        Action::StreamCutscenes(on) => {
            let mut cfg = live.config();
            cfg.stream_cutscenes = on;
            live.save(&cfg);
        }
        Action::StreamDialogueAudio(on) => {
            let mut cfg = live.config();
            cfg.stream_dialogue_audio = on;
            live.save(&cfg);
        }
        Action::StreamQuality(q) => {
            let mut cfg = live.config();
            cfg.stream_quality = q;
            live.save(&cfg);
        }
        Action::StoryAutoRally(on) => {
            let mut cfg = live.config();
            cfg.story_auto_rally = on;
            live.save(&cfg);
        }
        Action::StoryAutoPartner(on) => {
            let mut cfg = live.config();
            cfg.story_auto_partner = on;
            live.save(&cfg);
        }
        Action::StoryRevive(on) => {
            let mut cfg = live.config();
            cfg.story_revive = on;
            live.save(&cfg);
        }
        Action::StoryShareRewards(on) => {
            let mut cfg = live.config();
            cfg.story_share_rewards = on;
            live.save(&cfg);
        }
        Action::StoryNametags(on) => {
            let mut cfg = live.config();
            cfg.story_nametags = on;
            live.save(&cfg);
        }
        Action::StorySyncProps(on) => {
            let mut cfg = live.config();
            cfg.story_sync_props = on;
            live.save(&cfg);
        }
        Action::StoryEntMax(n) => {
            let mut cfg = live.config();
            cfg.story_ent_max = n;
            live.save(&cfg);
        }
        Action::ToggleForceCutscene => {
            let on = shared.toggle_manual_cutscene();
            shared.update(|s| {
                s.note = if on {
                    "Story Co-op: manual cutscene stream ON".into()
                } else {
                    "Story Co-op: manual cutscene stream OFF".into()
                };
            });
        }
        Action::RallyToHost => shared.request_rally(),
        Action::BoardHostVehicle => shared.request_board(),
        Action::SyncHostLoadout => shared.request_sync_loadout(),
        Action::Copy(text) => {
            crate::input::set_clipboard(&text);
        }
    }
}

unsafe fn hud(hook: &Hook, shared: &Shared) {
    let status = shared.status();
    // One notification per status change, not one per frame.
    if !status.note.is_empty() {
        if let Ok(mut last) = LAST_NOTE.lock() {
            if *last != status.note {
                *last = status.note.clone();
                if let Some(notify) = hook.notify {
                    if let Ok(text) = CString::new(status.note.replace('\0', "")) {
                        unsafe { notify(text.as_ptr() as *const u8) };
                    }
                }
            }
        }
    }
    if !HUD.load(Ordering::Relaxed) {
        return;
    }
    let peers = shared.peers();
    let max = CONFIG.get().map(|c| c.max_players).unwrap_or(0);
    let players = peers.len() + 1;

    // The status is one pill at the top centre: a bar of the state's colour,
    // the mod's name, then what the lobby is -- and, on the right and dimmed,
    // the node it is on.  The pill is the same size every frame, so a digit
    // changing never moves it and the line inside it never jumps.
    let (edge, detail, tint) = status_parts(&status, players, max);
    let left = (1.0 - STATUS_WIDTH) * 0.5;
    let top = 0.010;
    unsafe {
        rect(hook, left, top, STATUS_WIDTH, STATUS_HEIGHT, ink::GLASS);
        rect(hook, left, top, 0.0032, STATUS_HEIGHT, edge);
        rect(hook, left, top + STATUS_HEIGHT - 0.0012, STATUS_WIDTH, 0.0012, ink::LINE);
        let y = top + (STATUS_HEIGHT - STATUS_SIZE) * 0.5;
        text(hook, "LAN", left + 0.016, y, STATUS_SIZE, ink::ACCENT, 0);
        text(hook, &detail, left + 0.060, y, STATUS_SIZE, tint, 0);
        if status.connected {
            text(
                hook,
                &format!("{} ms", status.ping_ms),
                left + STATUS_WIDTH - 0.014,
                y,
                STATUS_SIZE - 0.002,
                ink::MUTED,
                2,
            );
        }
    }

    if !list_held() {
        return;
    }

    // Held down: who is in the lobby, right under the pill, and gone the moment
    // the key is let go.  The same width as the pill, so the two read as one
    // block and neither moves under the other.
    let mut names: Vec<(&str, bool)> = Vec::with_capacity(players);
    names.push(("you", true));
    names.extend(peers.iter().map(|(_, peer)| (peer.name.as_str(), false)));
    let top = top + STATUS_HEIGHT + 0.006;
    let height = LIST_HEAD + names.len() as f32 * LIST_LINE + 0.006;
    unsafe {
        rect(hook, left, top, LIST_WIDTH, height, ink::GLASS);
        rect(hook, left, top, LIST_WIDTH, 0.0014, ink::ACCENT);
        text(
            hook,
            if status.connected { "IN LOBBY" } else { "NO LOBBY" },
            left + 0.016,
            top + 0.005,
            LIST_SIZE,
            ink::MUTED,
            0,
        );
        if status.connected {
            let count = if max == 0 {
                players.to_string()
            } else {
                format!("{players}/{max}")
            };
            text(
                hook,
                &count,
                left + LIST_WIDTH - 0.014,
                top + 0.005,
                LIST_SIZE,
                ink::MUTED,
                2,
            );
        }
        for (i, (name, you)) in names.iter().enumerate() {
            let y = top + LIST_HEAD + i as f32 * LIST_LINE;
            rect(
                hook,
                left + 0.016,
                y + 0.006,
                0.006,
                0.006,
                if *you { ink::ACCENT } else { ink::OK },
            );
            text(
                hook,
                name,
                left + 0.030,
                y + 0.001,
                LIST_SIZE,
                if *you { ink::TEXT } else { ink::DIM },
                0,
            );
            if *you && !status.role.is_empty() {
                text(
                    hook,
                    &status.role,
                    left + LIST_WIDTH - 0.014,
                    y + 0.001,
                    LIST_SIZE - 0.002,
                    ink::MUTED,
                    2,
                );
            }
        }
    }
}

/// The status pill's font size, the fixed box around it, and the player list
/// under it.
const STATUS_SIZE: f32 = 0.0165;
const STATUS_HEIGHT: f32 = 0.038;
const STATUS_WIDTH: f32 = 0.52;
const LIST_SIZE: f32 = 0.016;
const LIST_LINE: f32 = 0.024;
const LIST_HEAD: f32 = 0.026;
const LIST_WIDTH: f32 = 0.52;

/// The status line on or off, and remembered in the settings file.
pub(crate) fn set_ui(shared: &Shared, shown: bool) {
    HUD.store(shown, Ordering::Relaxed);
    if let Some(live) = LIVE.get() {
        let mut cfg = live.config();
        cfg.hud = shown;
        live.save(&cfg);
    }
    shared.update(|s| {
        s.note = if shown {
            "ViceLAN: status line shown".into()
        } else {
            let hk = LIVE
                .get()
                .map(|l| l.config().hud_key.to_ascii_uppercase())
                .unwrap_or_else(|| "F3".into());
            format!("ViceLAN: status line hidden ({hk})")
        };
    });
}

/// `text`, cut to what fits on a menu line.
fn clip(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_string();
    }
    let head: String = text.chars().take(chars.saturating_sub(2)).collect();
    format!("{head}..")
}

/// What the status pill says, and in which colour: the bar's colour, the line
/// itself, and its tint.
fn status_parts(status: &Status, players: usize, max: u32) -> (u32, String, u32) {
    if !status.enabled {
        let key = CONFIG.get().map(|c| c.menu_key.to_ascii_uppercase()).unwrap_or_else(|| "F2".into());
        return (ink::MUTED, format!("not in a lobby    {key}: menu"), ink::DIM);
    }
    if !status.connected {
        return if status.error.is_empty() {
            (ink::WARN, "connecting...".into(), ink::WARN)
        } else {
            (ink::BAD, clip(&status.error, 40), ink::BAD)
        };
    }
    let mut parts: Vec<String> = Vec::new();
    if !status.code.is_empty() {
        parts.push(status.code.clone());
    }
    parts.push(if max == 0 {
        players.to_string()
    } else {
        format!("{players}/{max}")
    });
    if !status.role.is_empty() {
        parts.push(status.role.clone());
    }
    if status.story_in_cutscene {
        parts.push("CUTSCENE".into());
    } else if status.story_in_mission {
        parts.push("MISSION".into());
    }
    let edge = if status.role == "host" { ink::ACCENT } else { ink::OK };
    (edge, parts.join("   /   "), ink::TEXT)
}

/// A filled box; skipped when it would be invisible.  `rgba` is ViceHook's
/// `0xRRGGBBAA`, and a zero alpha is what the overlay itself skips.
unsafe fn rect(hook: &Hook, x: f32, y: f32, w: f32, h: f32, rgba: u32) {
    if rgba & 0xFF == 0 || w <= 0.0 || h <= 0.0 {
        return;
    }
    if let Some(rect) = hook.draw_rect {
        unsafe { rect(x, y, w, h, rgba) };
    }
}

/// A line of text, in `rgba`, aligned by the overlay's own `align` (`0` left,
/// `1` centre, `2` right) so a right-aligned value lands where it is put
/// rather than where an estimate of its width says.
unsafe fn text(hook: &Hook, line: &str, x: f32, y: f32, size: f32, rgba: u32, align: i32) {
    if rgba & 0xFF == 0 || line.is_empty() || size <= 0.0 {
        return;
    }
    if let Ok(text) = CString::new(line.replace('\0', "")) {
        unsafe { (hook.draw_text)(text.as_ptr() as *const u8, x, y, size, rgba, align) };
    }
}

// ---- Settings --------------------------------------------------------------

/// `ViceLAN/settings.ini`, beside the `.asi`: written by the menu, and by hand.
fn config_file(module: Module) -> Option<PathBuf> {
    Some(module_dir(module)?.join("ViceLAN").join("settings.ini"))
}

fn load_config(module: Module) -> Config {
    let Some(file) = config_file(module) else { return Config::default() };
    if let Ok(text) = std::fs::read_to_string(&file) {
        return Config::parse(&text);
    }
    if let Some(folder) = file.parent() {
        let _ = std::fs::create_dir_all(folder);
        let _ = std::fs::write(&file, Config::default_text());
    }
    Config::default()
}

fn module_dir(module: Module) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let len = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) };
    if len == 0 || len as usize >= buf.len() {
        return None;
    }
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    PathBuf::from(path).parent().map(|p| p.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hosts_street_is_the_circle_around_what_it_sent() {
        // Nothing sent: no street, and nothing of the client's is taken.
        assert_eq!(host_street(&[]), None);
        assert_eq!(host_street(&[[f32::NAN, 0.0, 0.0]]), None);
        // One thing: a circle of the least radius around it.
        let (centre, radius) = host_street(&[[100.0, 200.0, 5.0]]).unwrap();
        assert_eq!((centre, radius), ([100.0, 200.0], STREET_LEAST));
        // A street's worth: centred on them, reaching past the outermost.
        let spots = [[0.0, 0.0, 0.0], [100.0, 0.0, 3.0], [50.0, 60.0, 9.0], [50.0, -60.0, 1.0]];
        let street = host_street(&spots).unwrap();
        assert_eq!(street.0, [50.0, 0.0]);
        assert!((street.1 - (60.0 + STREET_MARGIN)).abs() < 1e-3, "{street:?}");
        for spot in spots {
            assert!(on_street(street, spot));
        }
        // Height is no part of it; a block away is off it, and so is a
        // client's own street on the far side of the map.
        assert!(on_street(street, [50.0, 0.0, 400.0]));
        assert!(!on_street(street, [50.0, 80.0, 0.0]));
        assert!(!on_street(street, [2000.0, -3000.0, 0.0]));
    }

    #[test]
    fn the_load_is_said_every_ten_seconds_and_starts_over() {
        let start = Instant::now();
        let mut load = Load::new(start);
        let mut said = Vec::new();
        // Thirty passes a second for twenty seconds: 2 ms each, one of 40 ms.
        for i in 1..=600u32 {
            let spent = Duration::from_millis(if i == 100 { 40 } else { 2 });
            if let Some(line) = load.add(spent, start + Duration::from_millis(u64::from(i) * 1000 / 30)) {
                said.push(line);
            }
        }
        assert_eq!(said.len(), 2, "{said:?}");
        assert_eq!(said[0], "load: 30 passes a second, 2.13 ms each, the longest 40.0 ms");
        assert_eq!(said[1], "load: 30 passes a second, 2.00 ms each, the longest 2.0 ms");
    }

    #[test]
    fn a_vector_packs_into_two_cells_and_back() {
        for p in [[0.0, 0.0, 0.0], [1.5, -2.25, 3.75], [-90.5, 12.0, 0.125]] {
            assert_eq!(unpack(pack(p)), p);
        }
    }

    #[test]
    fn a_weapon_group_is_the_games_own_hash() {
        // The game's hash for WEAPON_PISTOL, as GTA V's own tables give it.
        assert_eq!(joaat("WEAPON_PISTOL"), 0x1B06_D571);
        assert_eq!(joaat("weapon_pistol"), 0x1B06_D571); // names are hashed lower-case
        assert_ne!(joaat("GROUP_PISTOL"), joaat("GROUP_RIFLE"));
    }

    #[test]
    fn an_orders_status_is_asked_for_under_the_names_it_is_filed_by() {
        for (name, script, plain) in [
            ("GO_STRAIGHT_TO_COORD", id::SCRIPT_TASK_WALK_NAME, id::TASK_WALK_NAME),
            ("GO_TO_COORD_ANY_MEANS", id::SCRIPT_TASK_ANY_MEANS_NAME, id::TASK_ANY_MEANS_NAME),
            ("WANDER_STANDARD", id::SCRIPT_TASK_WANDER_NAME, id::TASK_WANDER_NAME),
            ("FOLLOW_TO_OFFSET_OF_ENTITY", id::SCRIPT_TASK_FOLLOW_NAME, id::TASK_FOLLOW_NAME),
        ] {
            assert_eq!(u64::from(joaat(&format!("SCRIPT_TASK_{name}"))), script, "{name}");
            assert_eq!(u64::from(joaat(&format!("TASK_{name}"))), plain, "{name}");
        }
        // Each order the probe gives reads its status under its own names.
        for trial in legs::ALL_TRIALS {
            let (script, plain) = trial_names(trial);
            assert_ne!(script, plain);
        }
        assert_eq!(trial_names(legs::Trial::FollowPlayer), (id::SCRIPT_TASK_FOLLOW_NAME, id::TASK_FOLLOW_NAME));
        assert_eq!(trial_names(legs::Trial::Street), (id::SCRIPT_TASK_WALK_NAME, id::TASK_WALK_NAME));
        assert_eq!(status_names(9), (id::SCRIPT_TASK_FOLLOW_NAME, id::TASK_FOLLOW_NAME));
        assert_eq!(status_names(1), (id::SCRIPT_TASK_WALK_NAME, id::TASK_WALK_NAME));
    }

    #[test]
    fn one_round_hurts_by_the_kind_of_gun() {
        assert_eq!(damage_in_group(joaat("GROUP_PISTOL")), 18);
        assert_eq!(damage_in_group(joaat("GROUP_SNIPER")), 80);
        assert_eq!(damage_in_group(joaat("GROUP_MELEE")), 0); // nothing to fire
        assert_eq!(damage_in_group(0xDEAD_BEEF), DEFAULT_DAMAGE);
        // A shotgun's one event stands for the whole blast.
        assert!(damage_in_group(joaat("GROUP_SHOTGUN")) > damage_in_group(joaat("GROUP_SMG")));
    }

    #[test]
    fn the_clock_is_compared_the_short_way_round() {
        assert_eq!(clock_apart([12, 0], [12, 0]), 0);
        assert_eq!(clock_apart([12, 4], [12, 0]), 4);
        assert_eq!(clock_apart([23, 58], [0, 2]), 4); // across midnight
        assert_eq!(clock_apart([0, 2], [23, 58]), 4);
        assert_eq!(clock_apart([3, 0], [15, 0]), 720);
    }

    #[test]
    fn headings_turn_the_short_way() {
        let pi = std::f32::consts::PI;
        assert!((shortest_angle(pi / 2.0) - pi / 2.0).abs() < 1e-5);
        assert!((shortest_angle(-pi / 2.0) + pi / 2.0).abs() < 1e-5);
        assert!((shortest_angle(3.0 * pi / 2.0) + pi / 2.0).abs() < 1e-5);
    }

    #[test]
    fn a_vector_takes_two_cells() {
        let v = Vec3::at([1.0, 2.0, 3.0]);
        assert_eq!((v.x, v.y, v.z, v.w), (1.0, 2.0, 3.0, 0.0));
    }

    #[test]
    fn the_configured_model_is_tried_first() {
        let rising = model_candidates("player_story000_00");
        assert_eq!(rising.first().copied(), Some(model::key("player_story000_00")));
        assert!(rising.len() > 2); // the protagonist first, then ambient peds
        let ambient = model_candidates("a_m_y_beach_01");
        assert_eq!(ambient.first().copied(), Some(model::key("a_m_y_beach_01")));
        assert!(ambient.contains(&model::key("player_story000_00")));
        assert!(!model_candidates("").is_empty());
        // The log names the model it is on, so a test in game can tell which
        // one the game actually streamed.
        assert_eq!(
            model_names("a_m_y_beach_01").first().map(String::as_str),
            Some("a_m_y_beach_01")
        );
    }

    #[test]
    fn a_late_model_is_not_reported_ready() {
        let models = Models::new(
            model_candidates("player_story000_00"),
            model_names("player_story000_00"),
            Instant::now(),
        );
        assert!(!models.ready());
        assert_eq!(models.key(), model::key("player_story000_00"));
    }
}
