# ViceLAN

Local-network multiplayer for GTA VI (America) on ViceHook. One PC hosts, the
others join its address with a lobby code, from the mod's own menu (**F2**).
Nothing goes to the Internet: no online service, no account.

Every player runs the mod and is the only authority on their own character.
The host's game runs a small server that passes each player's packets to the
others, and its world (clock, weather, police, the street around it) is the one
the others copy.

> **En français** : voir [plus bas](#en-français).

## What you need

- GTA VI (America) on a launcher that loads ViceHook, with `ViceHook.dll` in its
  `mods` folder.
- Two PCs or more on the same local network (same box, same Wi-Fi, or a LAN
  cable). No Internet connection is needed.
- The same version of ViceLAN on every PC: download the zip from the
  [Releases](https://github.com/CeDiBuG/vicelan/releases) page.

## Quick start

1. Install on every PC (see [Install](#install)), then start the game.
2. **Host** (one PC): press **F2**, tab **HOST**, **HOST A GAME**. The menu shows
   the address and the code to give the others; **COPY ADDRESS AND CODE** puts
   them on the clipboard.
3. **Join** (every other PC): **F2**, tab **JOIN** (Q/E change tabs), type the
   host's address and the code, **JOIN**.

The first time it hosts, Windows asks to let the game through its firewall:
allow it on **Private** networks. Or, once, in an administrator PowerShell on the
host:

```powershell
New-NetFirewallRule -DisplayName "ViceLAN" -Direction Inbound -Protocol TCP -LocalPort 7777,7778 -Action Allow -Profile Private
```

## The menu

**F2** opens and closes it (`menu_key` in the settings). Default hotkeys are
chosen to avoid VODKA's `F5–F10` bindings (every key can be remapped in
`ViceLAN\settings.ini`). While it is open the keyboard is the menu's: the game
does not walk, drive or fire on the keys it reads.

| Keys | |
|---|---|
| Q / E, Tab, or Left / Right | change tab |
| Up / Down | move |
| Enter | pick a row, start typing in a field, confirm what was typed |
| Left / Right on a number | change it |
| Ctrl+V | paste into the field being typed in |
| Esc | leave the field, then close the menu |

| Tab | What is on it |
|---|---|
| **HOST** | Your name, port (7777), max players, lobby code (kept from one session to the next, so the others come back with the same code after a restart), **HOST A GAME**. While hosting: the address and code to share, the state of the lobby, **STOP HOSTING**. |
| **JOIN** | Your name, the host's address (`192.168.1.20`; port 7777 is assumed), the lobby code, **JOIN**. While joined: the server, the state, **LEAVE THE LOBBY**. |
| **STORY** | Story Co-op toggle, cutscene streaming, mission dialogue audio, stream quality (`low` / `medium` / `high`: 24 / 30 / 40 fps), auto-partner Jason/Lucia, downed & revive, share cash & weapons, auto-rally, mission entity budget (`4..64`), plus Host **Force cutscene stream (End)** or Client **Rally to host (F12)** / **Board host vehicle** / **Sync weapons from host**. |
| **PLAYERS** | Who is in the lobby. |
| **OPTIONS** | The status line, sharing the host's street, 3D nametags & pings, mission props sync, how many of its peds and cars are shared. |

Typing works with any keyboard layout. On AZERTY the top row types digits
without Shift and the `;.` key types the dot, so an address goes in as is.

Outside the menu: **F3** (`hud_key`) hides the status line at the top of the
screen, holding **Alt** (`players_key`) shows who is in the lobby, **End**
toggles manual cutscene streaming on the host (`cutscene_key`), **F12**
rallies a client to the host or into a free passenger seat (`rally_key`),
and **B** drops a tactical world ping (`ping_key`).

**Xbox / PlayStation controllers**: hold **LB** and press **DPad Left** to
open/close the menu, **LB+DPad Up** to toggle cutscene streaming (host) or
rally to host (client), and **LB+DPad Down** to ping. Inside the menu:
**DPad** moves/adjusts, **LB/RB** switch tabs, **A/Cross** confirms, **B/Circle**
goes back or closes.

## Story Co-op

Everything runs inside `ViceLAN.asi` with no external helper apps. Play over
LAN or a direct VPN (Radmin VPN, ZeroTier, Tailscale):

- **Authoritative host**: only the host's story flow advances. Clients pause
  their own story flow automatically, mirror the host's HUD objective text,
  GPS waypoint, and color-coded mission markers (yellow vehicle, red hostile,
  green other, blue host), prioritize mission entities (`story_ent_max`, default
  40, up to 64, within 180 m) plus mission props (`story_sync_props`, up to 8
  so combat NPCs/vehicles are never starved), ride inside the host's vehicle
  as passengers without evicting story NPCs, and relay weapon damage (`h`) and
  burst-tyre hits to the host.
- **Auto-partner Jason & Lucia + outfit sync** (`story_auto_partner`): clients
  automatically play the opposite protagonist (`VI_CHANGE_PLAYER_PED`) when on
  foot and sync worn outfit pieces (`pedWornKeys` / `pedWornEquip`).
- **Downed & Revive** (`story_revive`): near-fatal hits put players into a
  30-second bleedout instead of instantly failing. Teammates within 3.5 m
  revive with **E** / **A** (native `hudPrompt`); **Backspace** gives up.
- **3D nametags, shared GPS waypoint & tactical pings**: projected teammate
  names, distance, health bars, and status badges (`story_nametags`), host
  waypoint mirrored onto client maps, and **B** / **LB+DPad Down** pings
  (point / enemy / vehicle, 12 s TTL).
- **Shared cash rewards & weapons** (`story_share_rewards`): host mission
  wallet increases are mirrored once to clients, and held weapon/ammo sync
  automatically in missions (or on demand with **Sync weapons from host**).
- **Vehicles, combat posture & explosions**: syncs car radio station (when
  riding with the host), tuning parts, license plates, burst tyres,
  open/broken doors, crouch/cover/reload/aim posture flags, and explosions
  (`ADD_OWNED_EXPLOSION` / `ADD_EXPLOSION`).
- **Cutscene & dialogue streaming**: uses a dedicated TCP stream on port
  `7778` (`stream_port=0` means `port + 1`), separate from the 20 Hz gameplay
  socket on `7777`. Pure-Rust codecs (`VLV1` DCT/delta video, `VA1` IMA-ADPCM
  audio) keep bandwidth low.
  - Host video capture uses GPU-accelerated **DXGI Desktop Duplication**
    (`24 / 30 / 40 fps` quality presets) and falls back automatically to
    `PrintWindow` (`PW_RENDERFULLCONTENT`) and then desktop `StretchBlt`.
  - Host audio capture tries **WASAPI Process Loopback** (Windows 10 20H1+/11)
    scoped to the game process so Discord/voice chat is excluded; falls back to
    system loopback if unavailable.
  - Client cutscene display requires **ViceHook 0.14.2+**
    (`createTextureFromPixels`, `setTexturePixels`, `drawImage`); older builds
    show a fallback status banner while audio continues.
  - During cutscenes (`story_mute_client=1`), only GTA VI's own local audio
    session is muted on the client so the host's stream plays cleanly.

> **En español**: todo corre dentro de `ViceLAN.asi` (sin apps externas), por
> LAN o VPN (Radmin VPN / ZeroTier / Tailscale). El **host** lleva la historia,
> las misiones y las cinemáticas (captura **DXGI GPU** a 24/30/40 fps); los
> clientes juegan como pareja (Jason/Lucia) con ropa sincronizada, sistema de
> **abatido y revivir** (30 s, **E/A** o **Backspace**), waypoint compartido,
> nametags 3D + barras de vida, ping táctico (**B**), dinero y armas
> compartidas, radio/piezas/matrícula/ruedas/puertas, explosiones, postura de
> combate y objetos de misión. Mando Xbox/PlayStation: **LB+Izq** abre el menú,
> **LB+Arriba** cinemática/reunirse, **LB+Abajo** ping. Teclas por defecto
> libres de conflicto con VODKA (`F5–F10`): **F2 > STORY**, **F3** HUD,
> **End/Fin** cinemática (host), **F12** reunirse (cliente), **B** ping. Abre
> los puertos TCP **7777 y 7778** en el firewall de Windows.

A game that was in a session when it closed goes back to it when it starts
again: a host reopens its lobby under the same code, a client dials it again.
**STOP HOSTING** / **LEAVE THE LOBBY** end that.

## A server without a game

`ViceLAN-Server.exe` is the same server as a console program, for a PC that does
not play, or to have it up before anybody starts the game:

```powershell
.\ViceLAN-Server.exe                                   # port 7777, a new code, 16 players
.\ViceLAN-Server.exe --port 9000 --code K7XQ2M --max 8
```

It prints the address and the code, opens that one lobby and keeps it open.
Every player, the PC it runs on included, **joins** it from the JOIN tab. In
such a lobby nobody's game owns the world: each keeps its own clock, weather
and street. Only one server can use a port: do not host from the game on the
PC that runs `ViceLAN-Server.exe` on the same port.

## Install

From a release zip, on every PC, with the game closed, in PowerShell in the
unzipped folder:

```powershell
.\install.ps1
```

That copies `mods\ViceLAN.asi` into `%LOCALAPPDATA%\victory\mods`, next to
`ViceHook.dll` (which must already be there), and keeps an existing
`ViceLAN\settings.ini`. For a launcher somewhere else:

```powershell
.\install.ps1 -Mods "J:\Games\vodka-win64\mods"
```

An older build of this mod installed as `Multi.asi` is renamed to
`Multi.asi.disabled`, so the two do not run side by side.

By hand: copy `ViceLAN.asi` into the mods folder; `ViceLAN\settings.ini` is
written on the first start.

The game must be able to use the network. If your launcher sandboxes it with no
network interface, nothing can connect: enable the network for the game there.

### Build it yourself

Rust (stable, `x86_64-pc-windows-msvc`) and the Visual Studio Build Tools
("Desktop development with C++"):

```powershell
.\windows\build.ps1
```

It runs `cargo build --release --locked` and writes `dist\ViceLAN-<version>.zip`.
`cargo test --release --lib` runs the tests: the menu, the settings, the
protocol, and the server against the mod's own network code. Tagging a version
`v*` on GitHub builds and attaches the zip (`.github/workflows/release.yml`).

## Settings

`ViceLAN\settings.ini`, beside `ViceLAN.asi`. The menu writes the session part;
every key is documented in the file itself ([`settings.example.ini`](settings.example.ini)).

| Key | |
|---|---|
| `enabled`, `mode` | In a session, and whether this game hosts (`host`) or joins (`join`). |
| `port`, `host_code`, `max_players` | The server this game hosts. |
| `join_addr`, `join_code` | The lobby this game joins. |
| `name` | Shown to the others; empty lets the server pick one. |
| `menu_key`, `hud_key`, `players_key`, `cutscene_key`, `rally_key`, `ping_key`, `hud` | Hotkeys (`f2`, `f3`, `alt`, `end`, `f12`, `b`) and the status line. |
| `sync_hz` | Position packets a second (20). |
| `entities`, `ent_max`, `ent_radius`, `ent_hz`, `local_population` | The host's street, shared with the others. |
| `story_coop`, `story_ent_max`, `story_auto_rally`, `story_auto_partner`, `story_revive`, `story_share_rewards`, `story_nametags`, `story_sync_props` | Story Co-op toggles and mission entity cap (`4..64`, default `40`). |
| `stream_cutscenes`, `stream_dialogue_audio`, `stream_quality`, `stream_port`, `story_mute_client` | Cutscene/dialogue media streaming (`low`/`medium`/`high`: 24/30/40 fps). |
| `ped_model`, `gait`, `peds_walk`, `drivers`, `in_air`, `legs_test` | How the other players and the shared street are drawn. |

### If a client lags

The host's street is the usual cause: lower **Peds and cars shared**
(`ent_max`, 8) or turn **Share the host's street** off (`entities=0`).
`ViceHook.log` has a `load: N passes a second` line every ten seconds that shows
what the mod costs.

## What it syncs

| | |
|---|---|
| Position, heading | 20 times a second (`sync_hz`), drawn between the last two packets |
| Health, alive/dead | each packet |
| The character | each player is drawn as the model they play (`ped_model` until it streams in) |
| A player in a car | the car crosses over with them: model, position, heading; a car that never streams in is replaced by one every build has |
| Guns and shots | the gun in hand, and each round fired, fired again on the other side |
| Clock, weather, wanted level | read in the host's game, applied by the clients |
| Peds and cars near the host | up to `ent_max` of them, rebuilt as puppets that walk and drive themselves |
| Not | animations (this build has no animation task), the missions and the story, which are each save's own |

**The host's game is the clock, the sky and the police for everybody**: it reads
the time, the weather and its wanted level and puts them in its packets; a
client applies them when they drift. The game then sends its own patrols after
every player from the same wanted level.

**The host's street**: the host reads the peds and vehicles its game keeps
around it, keeps the nearest, and sends them a few times a second. A client
creates a puppet for each, gives a ped a walk task and a car a driver, and
deletes them when the host no longer has them. While that street is coming in,
the client's own pedestrians and traffic are held at zero
(`local_population=0`), so there is one city, not two.

**The other players** are placed inside the segment their last two packets
describe, on every frame ([`src/glide.rs`](src/glide.rs)), so a player walking
the street is drawn walking at the game's frame rate rather than jumping from
packet to packet; their legs get a walk task ([`src/legs.rs`](src/legs.rs)).

## How it is laid out

| File | |
|---|---|
| [`src/menu.rs`](src/menu.rs) | the menu: keys in, actions and boxes to draw out; no game in it, so it is tested |
| [`src/input.rs`](src/input.rs) | the keyboard (through ViceHook's handler, translated by the keyboard layout) and the clipboard |
| [`src/game.rs`](src/game.rs) | ViceHook's exports, the script fiber, the puppets, the status line, the menu painted |
| [`src/net.rs`](src/net.rs) | host or join, `hello`, the lobby, the relay loop, reconnection |
| [`src/relay.rs`](src/relay.rs) | the server: lobbies and relay on one TCP port |
| [`src/bin/server.rs`](src/bin/server.rs) | that server as `ViceLAN-Server.exe` |
| [`src/proto.rs`](src/proto.rs) | the envelopes and the packets |
| [`src/ws.rs`](src/ws.rs), [`src/netio.rs`](src/netio.rs) | WebSocket client, plain TCP |
| [`src/share.rs`](src/share.rs) | what the network thread and the script fiber exchange |
| [`src/config.rs`](src/config.rs), [`src/live.rs`](src/live.rs) | the settings file, re-read while the game runs |
| [`src/entities.rs`](src/entities.rs) | the host's street on the wire, matched to the client's puppets |
| [`src/legs.rs`](src/legs.rs), [`src/glide.rs`](src/glide.rs), [`src/model.rs`](src/model.rs) | walking, interpolation, model keys |
| [`src/story.rs`](src/story.rs), [`src/codec.rs`](src/codec.rs), [`src/stream.rs`](src/stream.rs) | Story Co-op state machine, pure-Rust video/audio codecs (`VLV1`/`VA1`), binary TCP media server/client |
| [`src/capture.rs`](src/capture.rs), [`src/audio.rs`](src/audio.rs) | Windows game-window capture and WASAPI loopback/playback/session mute |

The network thread never calls a native and the script fiber never blocks: the
fiber writes the local player into `Shared` once a frame and reads the others
back; the thread does the rest.

## Troubleshooting

| What you see | What to do |
|---|---|
| `no server at 192.168.x.x:7777` on the client | Check the host is hosting (F2 > HOST shows its address), that both PCs are on the same network, and that the host's firewall lets the game in (see [Quick start](#quick-start)). Open `http://<host address>:7777/` in a browser on the client: it answers `ViceLAN server ...` when the port is reachable. |
| `no lobby XXXXXX on ...` | The code is wrong, or the host stopped hosting. Copy it again from the host's HOST tab. |
| `cannot listen on port 7777` on the host | Something else uses the port (`ViceLAN-Server.exe`, another game). Close it, or pick another port on the HOST tab and give the others `IP:port`. |
| F2 does nothing | Check `ViceHook.log` in the mods folder for a `ViceLAN` line. No line: the `.asi` is not in the folder the launcher loads. Another key: `menu_key=` in `ViceLAN\settings.ini`. |
| The client stutters | See [If a client lags](#if-a-client-lags). |
| Both players see the same character | The other player's model has not streamed in yet: it shows `ped_model` for up to 12 s. |

`ViceHook.log`, next to the mods, says what the mod does: every connection,
lobby, player joining or leaving, and error.

## Limits

- Everyone must run the same version of the mod.
- A lobby lives on one server and ends with it. A host that restarts reopens
  it under the same code, and the clients come back on their own.
- The code keeps strangers on the same network out of the lobby by mistake, not
  on purpose: there is no encryption and no password. Play on a network you
  trust.

## En français

**ViceLAN** est un mod multijoueur en réseau local pour GTA VI (America) sur
ViceHook. Pas d'Internet, pas de compte.

1. **Installer** sur chaque PC, jeu fermé : décompresser le zip des
   [Releases](https://github.com/CeDiBuG/vicelan/releases), puis
   dans PowerShell, dans ce dossier : `.\install.ps1`
   (ou `.\install.ps1 -Mods "J:\chemin\vers\launcher\mods"`).
2. **Héberger** (un seul PC) : **F2**, onglet **HOST**, **HOST A GAME**. Le menu
   affiche l'adresse et le code à donner aux autres ; **COPY ADDRESS AND CODE**
   les copie. Autoriser le jeu dans le pare-feu Windows (réseaux privés).
3. **Rejoindre** (les autres PC) : **F2**, onglet **JOIN** (Q/E pour changer
   d'onglet), taper l'adresse de l'hôte et le code, **JOIN**.

Touches du menu (choisies pour éviter les touches **F5–F10** de VODKA, toutes
modifiables dans `settings.ini`) : flèches pour se déplacer, Entrée pour choisir
ou taper, Échap pour fermer, Ctrl+V pour coller. La saisie marche en AZERTY.
**F3** cache la barre d'état, **Alt** maintenu affiche les joueurs.

**Mode Histoire Coop** : **F2 > STORY** (TCP **7777 et 7778** ouverts sur
l'hôte). **End/Fin** force la diffusion d'une cinématique (hôte) ; **F12**
rejoint l'hôte ou monte en passager (client). Nécessite **ViceHook 0.14.2+**
pour l'affichage vidéo et Windows 10 20H1+ pour la capture audio du jeu seul.

Si un PC rame : **F2 > OPTIONS**, baisser « Peds and cars shared » ou couper
« Share the host's street ». En cas de souci, voir
[Troubleshooting](#troubleshooting) et le fichier `ViceHook.log`.

## Credits and licence

ViceLAN is a fork of [**Kerosene Multi**](https://github.com/Satanas1275/Kerosene-multiplayer)
by Satanas1275 and its contributors, under the same licence.
This fork replaced its online service with a server on the local network,
replaced its menu with the mod's own, and added per-player models.

The code is under the Creative Commons
[Attribution-NonCommercial-ShareAlike 4.0 International](https://creativecommons.org/licenses/by-nc-sa/4.0/)
licence (`LICENSE`): play it, change it, pass it on, with credit, without
selling it, and under the same terms.

What it links against keeps its own terms: ViceHook is MIT, and the natives it
exposes (`sdk/inc/natives.h`) are CC BY 4.0. The emulator and the game are not
this repository's, and neither is their licence.
