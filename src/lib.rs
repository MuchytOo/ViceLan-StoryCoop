//! # ViceLAN
//!
//! Local-network multiplayer for America on ViceHook: every player runs this
//! mod and is the only authority on their own ped; one of them hosts, and the
//! server in their game ([`relay`]) passes the state packets between the
//! members of the lobby.  The others join it by its address and code, from the
//! mod's own menu ([`menu`], F7 in game).
//!
//! The crate is two halves that never block each other:
//!
//! * [`net`] runs on a thread of its own: the WebSocket to the server, the
//!   lobby, the relay loop, reconnection.  It needs sockets and the system
//!   clock, nothing else.
//! * `game` runs inside the game's script fiber (ViceHook), reads the local
//!   player, draws the remote ones and the menu, and writes what it sees into
//!   [`share`].
//!
//! [`netio`] and [`ws`] are the network plumbing (plain TCP plus a small
//! WebSocket client), [`proto`] is the wire protocol, [`config`] the
//! `ViceLAN/settings.ini` file, [`live`] its copy kept in step while the game
//! runs, [`entities`] the neighbourhood the host replicates, and [`model`] the
//! game's model keys.

pub mod codec;
pub mod config;
pub mod entities;
pub mod glide;
pub mod legs;
pub mod live;
pub mod menu;
pub mod model;
pub mod net;
pub mod netio;
pub mod proto;
pub mod relay;
pub mod share;
pub mod story;
pub mod stream;
pub mod ws;

#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod game;
#[cfg(windows)]
mod input;

/// This build, as the server is told in `hello`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(windows)]
#[unsafe(no_mangle)]
pub extern "system" fn DllMain(module: *mut core::ffi::c_void, reason: u32, _reserved: *mut core::ffi::c_void) -> i32 {
    // Nothing is done under the loader lock: the thread does the work, and the
    // fiber is unregistered before this code can be unmapped.
    match reason {
        1 => game::start(module),  // DLL_PROCESS_ATTACH
        0 => game::stop(module),   // DLL_PROCESS_DETACH
        _ => {}
    }
    1
}
