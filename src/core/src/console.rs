//! The USB console (docs/firmware.md, "Network setup and config"): line editing, the setup
//! commands, and the `stats` report. The firmware only moves bytes and acts on the returned
//! [`Action`].
//!
//! Changes are staged: `save` writes them to flash and `reboot` applies them.

use core::fmt::{self, Write};

use crate::board::Board;
use crate::node::State;
use crate::peers::Mac;
use crate::protocol::Key;
use crate::protocol::Role;
use crate::settings::{BATCH_US, Bitrate, CHANNELS, PhyRate, Settings, SettingsError};

/// The longest line kept; longer input is cut off.
pub const MAX_LINE: usize = 96;

/// Collects typed bytes into lines. Accepts CR, LF or CRLF; backspace and DEL erase.
#[derive(Clone, Debug)]
pub struct LineBuffer {
    buf: [u8; MAX_LINE],
    len: usize,
    last_cr: bool,
}

impl Default for LineBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl LineBuffer {
    pub fn new() -> Self {
        Self {
            buf: [0; MAX_LINE],
            len: 0,
            last_cr: false,
        }
    }

    /// Feeds one byte; returns the finished line (without the ending) when it completes one.
    /// Non-ASCII bytes are dropped.
    pub fn push(&mut self, byte: u8) -> Option<&str> {
        let after_cr = core::mem::replace(&mut self.last_cr, byte == b'\r');
        match byte {
            b'\n' if after_cr => None,
            b'\r' | b'\n' => {
                let n = core::mem::take(&mut self.len);
                Some(core::str::from_utf8(&self.buf[..n]).unwrap_or(""))
            }
            0x08 | 0x7F => {
                self.len = self.len.saturating_sub(1);
                None
            }
            0x20..=0x7E if self.len < MAX_LINE => {
                self.buf[self.len] = byte;
                self.len += 1;
                None
            }
            _ => None,
        }
    }
}

/// What the firmware does after a command.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    None,
    /// Write the staged settings to flash, then report with [`Console::saved`].
    Save,
    Reboot,
    /// Print [`write_stats`].
    Stats,
}

/// What a command needs from the board.
#[derive(Clone, Copy, Debug)]
pub struct Context {
    /// The MAC this board sends from.
    pub mac: Mac,
    /// A random number, for `set network_id new`.
    pub random: u32,
    /// Random bytes for `set key new`, if a true random source is running.
    pub random_key: Option<Key>,
}

/// The settings being edited, and whether they differ from flash.
#[derive(Clone, Debug)]
pub struct Console {
    pub staged: Settings,
    dirty: bool,
}

const HELP: &str = "\
commands:
  show                     the settings (staged)
  mac                      this board's MAC
  set network_id <hex>|new the droid's network ID (the same on every board)
  set key <32 hex>|new     the droid's network key (the same on every board)
  key                      print the staged key, to copy to another board
  set channel <1-13>       Wi-Fi channel (Amidala's soft AP channel)
  set node_id <40-49>|none this board's DroneCAN node ID
  set bitrate 1000000|500000
  set batch_us <100-20000> batching window
  set phy_rate <rate>      ESP-NOW rate: 1m 2m 5.5m 11m 6m 12m 24m 54m
  defaults                 stage the factory settings
  save                     write the staged settings to flash
  reboot                   restart, applying saved settings
  stats                    link and peer counters";

impl Console {
    pub fn new(settings: Settings) -> Self {
        Self {
            staged: settings,
            dirty: false,
        }
    }

    pub fn has_unsaved_changes(&self) -> bool {
        self.dirty
    }

    /// The firmware reports how [`Action::Save`] went.
    pub fn saved(&mut self, ok: bool, out: &mut impl Write) -> fmt::Result {
        if ok {
            self.dirty = false;
            writeln!(out, "saved; reboot to apply")
        } else {
            writeln!(out, "error: could not write flash")
        }
    }

    /// Runs one command line.
    pub fn run(&mut self, line: &str, ctx: &Context, out: &mut impl Write) -> Action {
        self.execute(line, ctx, out).unwrap_or(Action::None)
    }

    fn execute(
        &mut self,
        line: &str,
        ctx: &Context,
        out: &mut impl Write,
    ) -> Result<Action, fmt::Error> {
        let mut words = line.split_whitespace();
        let Some(cmd) = words.next() else {
            return Ok(Action::None);
        };
        let args: [Option<&str>; 3] = [words.next(), words.next(), words.next()];
        let action = match (cmd, args) {
            ("help" | "?", _) => {
                writeln!(out, "{HELP}")?;
                Action::None
            }
            ("show", [None, ..]) => {
                self.show(out)?;
                Action::None
            }
            ("mac", [None, ..]) => {
                writeln!(out, "{}", MacFmt(&ctx.mac))?;
                Action::None
            }
            ("set", [Some(key), Some(value), None]) => {
                let before = self.staged;
                match self.set(key, value, ctx) {
                    Ok(()) => {
                        self.dirty |= self.staged != before;
                        self.show_key(key, out)?;
                    }
                    Err(e) => writeln!(out, "error: {e}")?,
                }
                Action::None
            }
            ("key", [None, ..]) => {
                match &self.staged.key {
                    Some(key) => writeln!(out, "{}", KeyFmt(key))?,
                    None => writeln!(out, "unset")?,
                }
                Action::None
            }
            ("defaults", [None, ..]) => {
                self.staged = Settings::default();
                self.dirty = true;
                writeln!(out, "factory settings staged; save to keep them")?;
                Action::None
            }
            ("save", [None, ..]) => Action::Save,
            ("reboot", [None, ..]) => {
                if self.dirty {
                    writeln!(out, "discarding unsaved changes")?;
                }
                Action::Reboot
            }
            ("stats", [None, ..]) => Action::Stats,
            _ => {
                writeln!(out, "error: unknown command; type help")?;
                Action::None
            }
        };
        Ok(action)
    }

    fn set(&mut self, key: &str, value: &str, ctx: &Context) -> Result<(), Msg> {
        let s = &mut self.staged;
        match key {
            "network_id" => {
                let id = if value == "new" {
                    ctx.random
                } else {
                    parse_hex_u32(value).ok_or(Msg(NETWORK_ID_FORM))?
                };
                s.set_network_id(id).map_err(Msg::from)
            }
            "key" => {
                let key = if value == "new" {
                    ctx.random_key
                        .ok_or(Msg("no true random source; use set key <32 hex>"))?
                } else {
                    parse_key(value).ok_or(Msg(KEY_FORM))?
                };
                s.set_key(key).map_err(Msg::from)
            }
            "channel" => s
                .set_channel(
                    value
                        .parse()
                        .map_err(|_| Msg::from(SettingsError::Channel))?,
                )
                .map_err(Msg::from),
            "node_id" => {
                let id = match value {
                    "none" => None,
                    v => Some(v.parse().map_err(|_| Msg::from(SettingsError::NodeId))?),
                };
                s.set_node_id(id).map_err(Msg::from)
            }
            "bitrate" => {
                s.bitrate = match value {
                    "1000000" | "1m" => Bitrate::M1,
                    "500000" | "500k" => Bitrate::K500,
                    _ => return Err(Msg("bitrate is 1000000 or 500000")),
                };
                Ok(())
            }
            "batch_us" => s
                .set_batch_us(
                    value
                        .parse()
                        .map_err(|_| Msg::from(SettingsError::BatchUs))?,
                )
                .map_err(Msg::from),
            "phy_rate" => {
                s.phy_rate = PhyRate::from_name(value)
                    .ok_or(Msg("phy_rate is one of 1m 2m 5.5m 11m 6m 12m 24m 54m"))?;
                Ok(())
            }
            _ => Err(Msg("unknown setting; type help")),
        }
    }

    fn show(&self, out: &mut impl Write) -> fmt::Result {
        for key in [
            "network_id",
            "key",
            "channel",
            "node_id",
            "bitrate",
            "batch_us",
            "phy_rate",
        ] {
            self.show_key(key, out)?;
        }
        if !self.staged.air_ready() {
            writeln!(out, "(off the air until network_id and key are set)")?;
        }
        if self.dirty {
            writeln!(out, "(unsaved changes: save, then reboot)")?;
        }
        Ok(())
    }

    fn show_key(&self, key: &str, out: &mut impl Write) -> fmt::Result {
        let s = &self.staged;
        write!(out, "{key:<11} ")?;
        match key {
            "network_id" => match s.network_id {
                Some(id) => writeln!(out, "0x{id:08X}"),
                None => writeln!(out, "unset"),
            },
            "channel" => writeln!(out, "{}", s.channel),
            "node_id" => match s.node_id {
                Some(id) => writeln!(out, "{id}"),
                None => writeln!(out, "unset"),
            },
            "bitrate" => writeln!(out, "{}", s.bitrate.bits_per_second()),
            "batch_us" => writeln!(out, "{}", s.batch_us),
            "key" => writeln!(
                out,
                "{}",
                if s.key.is_some() {
                    "set (key prints it)"
                } else {
                    "unset"
                }
            ),
            _ => writeln!(out, "{}", s.phy_rate.name()),
        }
    }
}

const NETWORK_ID_FORM: &str = "network_id is 1 to 8 hex digits, not 0, like 0x1A2B3C4D, or new";
const KEY_FORM: &str = "key is 32 hex digits, not all zero, or new";

/// An error message for the console.
#[derive(Clone, Copy, Debug)]
struct Msg(&'static str);

impl fmt::Display for Msg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl From<SettingsError> for Msg {
    fn from(e: SettingsError) -> Self {
        Msg(match e {
            SettingsError::Channel => "channel is 1 to 13",
            SettingsError::NodeId => "node_id is 40 to 49, or none",
            SettingsError::BatchUs => "batch_us is 100 to 20000",
            SettingsError::NetworkId => NETWORK_ID_FORM,
            SettingsError::Key => KEY_FORM,
        })
    }
}

const _: () = assert!(*CHANNELS.start() == 1 && *BATCH_US.start() == 100);

/// Parses a key: 32 hex digits, either case.
fn parse_key(s: &str) -> Option<Key> {
    if s.len() != 32 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut key = [0u8; 16];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(key)
}

/// Formats a key as 32 lowercase hex digits.
struct KeyFmt<'a>(&'a Key);

impl fmt::Display for KeyFmt<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

fn parse_hex_u32(s: &str) -> Option<u32> {
    let digits = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    if digits.is_empty() || digits.len() > 8 {
        return None;
    }
    u32::from_str_radix(digits, 16).ok()
}

/// Formats a MAC as `02:00:00:00:00:01`.
pub struct MacFmt<'a>(pub &'a Mac);

impl fmt::Display for MacFmt<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let m = self.0;
        write!(
            f,
            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            m[0], m[1], m[2], m[3], m[4], m[5]
        )
    }
}

/// The CAN side's state, from the TWAI adapter.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct WireStatus {
    pub frames_rx: u32,
    pub frames_tx: u32,
    /// Transmissions the controller gave up on (no acknowledgement, error passive, bus off).
    pub tx_failed: u32,
    pub rx_error_count: u8,
    pub tx_error_count: u8,
    pub bus_off: bool,
}

/// The `stats` report.
pub fn write_stats(
    out: &mut impl Write,
    board: &Board,
    wire: &WireStatus,
    now_us: u64,
) -> fmt::Result {
    let gw = board.gateway();
    let s = gw.stats();
    let online = gw.peers().filter(|p| p.is_online(now_us)).count();
    let total = gw.peers().count();
    writeln!(
        out,
        "uptime {} s, peers online {online}/{total}",
        now_us / 1_000_000
    )?;
    writeln!(
        out,
        "wire: rx {} tx {} tx-failed {} queue-dropped {} errors rx {} tx {}{}",
        wire.frames_rx,
        wire.frames_tx,
        wire.tx_failed,
        s.wire_tx_dropped,
        wire.rx_error_count,
        wire.tx_error_count,
        if wire.bus_off { " BUS OFF" } else { "" }
    )?;
    writeln!(
        out,
        "air: to {} from {} no-peer {} queue-dropped {} tx-failed {}",
        s.frames_to_air, s.frames_from_air, s.frames_no_peer, s.air_queue_dropped, s.air_tx_failed
    )?;
    writeln!(
        out,
        "echoes {} foreign {} rejected {} peers-full {}",
        s.loop_suspect, s.packets_foreign, s.packets_rejected, s.peers_full
    )?;
    match board.node() {
        Some(n) => {
            let state = match n.state() {
                State::Listening => "listening",
                State::Online => "online",
                State::IdConflict => "STOPPED: another node has this ID",
            };
            let c = board.condition(now_us);
            let health = if c.bus_off {
                "error"
            } else if c.degraded {
                "warning"
            } else {
                "ok"
            };
            writeln!(out, "node {} {state}, health {health}", n.id())?;
            if let Some(u) = n.updater() {
                if u.confirming() {
                    writeln!(out, "update: new image running, not confirmed yet")?;
                } else if u.in_progress() {
                    writeln!(out, "update: in progress, {} bytes received", u.received())?;
                } else if let Some(why) = u.failure() {
                    writeln!(out, "update: last one failed: {why:?}")?;
                }
            }
        }
        None => writeln!(out, "node none")?,
    }
    for p in gw.peers() {
        let role = match p.role {
            Some(Role::Gateway) => "gateway",
            Some(Role::AirNode) => "air-node",
            Some(Role::Monitor) => "monitor",
            None => "unknown",
        };
        writeln!(
            out,
            "peer {} {role} node {} {} rssi {} heard {} ms ago rx {} lost {} dup {}",
            MacFmt(&p.mac),
            p.node_id,
            if p.is_online(now_us) {
                "online"
            } else {
                "offline"
            },
            p.rssi_dbm,
            p.last_heard_ms(now_us),
            p.stats.packets_rx,
            p.stats.packets_lost,
            p.stats.packets_duplicate
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::{Config, Gateway};
    use crate::node::{Identity, LISTEN_US, NAME, Node};
    use pundercan::update::descriptor::AppDescriptor;

    const CTX: Context = Context {
        mac: [0x02, 0, 0, 0, 0, 0xAA],
        random: 0x1234_ABCD,
        random_key: Some([0xA5; 16]),
    };

    fn run(c: &mut Console, line: &str) -> (Action, String) {
        let mut out = String::new();
        let a = c.run(line, &CTX, &mut out);
        (a, out)
    }

    #[test]
    fn line_buffer_handles_endings_and_editing() {
        let mut lb = LineBuffer::new();
        let mut lines = Vec::new();
        for &b in b"show\r\nmac\nsex\x08t x\x7F\r\xFF\x01\n" {
            if let Some(l) = lb.push(b) {
                lines.push(l.to_owned());
            }
        }
        assert_eq!(lines, ["show", "mac", "set ", ""]);
    }

    #[test]
    fn line_buffer_cuts_long_lines() {
        let mut lb = LineBuffer::new();
        for _ in 0..MAX_LINE + 10 {
            assert_eq!(lb.push(b'a'), None);
        }
        assert_eq!(lb.push(b'\n').unwrap().len(), MAX_LINE);
    }

    #[test]
    fn shows_settings_and_help() {
        let mut c = Console::new(Settings::default());
        let (a, out) = run(&mut c, "show");
        assert_eq!(a, Action::None);
        assert!(out.contains("network_id  unset"));
        assert!(out.contains("key         unset"));
        assert!(out.contains("off the air"));
        assert!(!out.contains("unsaved"));
        assert!(run(&mut c, "help").1.contains("set key"));
        assert_eq!(run(&mut c, "mac").1, "02:00:00:00:00:aa\n");
        assert_eq!(run(&mut c, "   ").0, Action::None);
        assert!(run(&mut c, "bogus").1.starts_with("error: unknown command"));
        assert!(run(&mut c, "show extra").1.starts_with("error"));
    }

    #[test]
    fn sets_values_and_tracks_unsaved_changes() {
        let mut c = Console::new(Settings::default());
        assert_eq!(
            run(&mut c, "set network_id 0xdeadBEEF").1,
            "network_id  0xDEADBEEF\n"
        );
        assert!(c.has_unsaved_changes());
        run(&mut c, "set network_id new");
        assert_eq!(c.staged.network_id, Some(0x1234_ABCD));
        run(&mut c, "set channel 11");
        run(&mut c, "set node_id 45");
        run(&mut c, "set bitrate 500000");
        run(&mut c, "set batch_us 3000");
        run(&mut c, "set phy_rate 24m");
        let s = c.staged;
        assert_eq!(
            (s.channel, s.node_id, s.bitrate, s.batch_us, s.phy_rate),
            (11, Some(45), Bitrate::K500, 3000, PhyRate::G24M)
        );
        run(&mut c, "set node_id none");
        run(&mut c, "set bitrate 1m");
        assert_eq!((c.staged.node_id, c.staged.bitrate), (None, Bitrate::M1));
        assert!(run(&mut c, "show").1.contains("unsaved changes"));
    }

    #[test]
    fn reports_bad_values() {
        let mut c = Console::new(Settings::default());
        for (line, msg) in [
            ("set network_id xyz", "hex"),
            ("set network_id 0x123456789", "hex"),
            ("set network_id 0x", "hex"),
            ("set network_id 0", "not 0"),
            ("set network_id 0x00000000", "not 0"),
            ("set channel 14", "1 to 13"),
            ("set channel x", "1 to 13"),
            ("set node_id 12", "40 to 49"),
            ("set node_id x", "40 to 49"),
            ("set bitrate 250000", "1000000 or 500000"),
            ("set batch_us 5", "100 to 20000"),
            ("set batch_us x", "100 to 20000"),
            ("set phy_rate 7m", "one of"),
            ("set colour blue", "unknown setting"),
            ("set channel", "unknown command"),
        ] {
            let out = run(&mut c, line).1;
            assert!(
                out.starts_with("error") && out.contains(msg),
                "{line}: {out}"
            );
        }
        assert!(!c.has_unsaved_changes());
    }

    #[test]
    fn sets_and_prints_the_key() {
        let mut c = Console::new(Settings::default());
        assert_eq!(run(&mut c, "key").1, "unset\n");
        assert_eq!(
            run(&mut c, "set key 0F1E2D3C4B5A69788796a5b4c3d2e1f0").1,
            "key         set (key prints it)\n"
        );
        assert!(c.has_unsaved_changes());
        assert_eq!(run(&mut c, "key").1, "0f1e2d3c4b5a69788796a5b4c3d2e1f0\n");
        let shown = run(&mut c, "show").1;
        assert!(!shown.contains("0f1e"), "show never prints the key");
        assert!(shown.contains("off the air until network_id and key"));
        run(&mut c, "set network_id 1");
        assert!(!run(&mut c, "show").1.contains("off the air"));
        run(&mut c, "set key new");
        assert_eq!(c.staged.key, Some([0xA5; 16]));
        for bad in [
            "0f1e2d3c4b5a69788796a5b4c3d2e1f",
            "0f1e2d3c4b5a69788796a5b4c3d2e1f00",
            "0f1e2d3c4b5a69788796a5b4c3d2e1fg",
            "0f1e2d3c4b5a69788796a5b4c3d2e1é",
            "+f1e2d3c4b5a69788796a5b4c3d2e1f0",
            "00000000000000000000000000000000",
        ] {
            let out = run(&mut c, &format!("set key {bad}")).1;
            assert!(out.contains("32 hex digits"), "{bad}: {out}");
        }
        assert_eq!(c.staged.key, Some([0xA5; 16]));
        assert!(run(&mut c, "key extra").1.starts_with("error"));
        let no_entropy = Context {
            random_key: None,
            ..CTX
        };
        let mut out = String::new();
        c.run("set key new", &no_entropy, &mut out);
        assert!(out.contains("no true random source"), "{out}");
        assert_eq!(c.staged.key, Some([0xA5; 16]));
    }

    #[test]
    fn save_reboot_stats_and_defaults() {
        let mut c = Console::new(Settings::default());
        run(&mut c, "set channel 3");
        assert_eq!(run(&mut c, "save").0, Action::Save);
        let mut out = String::new();
        c.saved(false, &mut out).unwrap();
        assert!(out.contains("could not write") && c.has_unsaved_changes());
        let (a, out) = run(&mut c, "reboot");
        assert_eq!(a, Action::Reboot);
        assert!(out.contains("discarding"));
        let mut out = String::new();
        c.saved(true, &mut out).unwrap();
        assert_eq!(out, "saved; reboot to apply\n");
        assert_eq!(run(&mut c, "reboot"), (Action::Reboot, String::new()));
        assert_eq!(run(&mut c, "stats").0, Action::Stats);
        run(&mut c, "defaults");
        assert_eq!(c.staged, Settings::default());
        assert!(c.has_unsaved_changes());
        // Setting a value to what it already is changes nothing.
        let mut c = Console::new(Settings::default());
        run(&mut c, "set channel 1");
        assert!(!c.has_unsaved_changes());
    }

    #[test]
    fn writes_stats() {
        use crate::protocol::{Announce, Header, Kind, MAX_PAYLOAD, encode_announce};
        let peer = [0x02, 0, 0, 0, 0, 1];
        let config = Config {
            network_id: 1,
            key: [3; 16],
            boot_id: 1,
            node_id: 40,
            sw_version: (0, 1),
            batch_us: 1000,
        };
        let mut announce = [0; MAX_PAYLOAD];
        let header = Header {
            kind: Kind::Announce,
            network_id: 1,
            boot_id: 9,
            seq: 0,
            time_us: 0,
        };
        let body = Announce {
            role: Role::AirNode,
            node_id: 45,
        };
        let len = encode_announce(&header, &body, &config.key, &mut announce);
        let announce = &announce[..len];
        let wire = WireStatus {
            frames_rx: 5,
            bus_off: true,
            ..WireStatus::default()
        };
        let mut out = String::new();
        let mut board = Board::new(Gateway::new(config, 0), None, 1);
        board.on_air_packet(&peer, announce, -60, 1_000_000);
        write_stats(&mut out, &board, &wire, 2_000_000).unwrap();
        assert!(out.starts_with("uptime 2 s, peers online 0/1\n"));
        assert!(out.contains("wire: rx 5 tx 0"));
        assert!(out.contains("BUS OFF"));
        assert!(
            out.contains("peer 02:00:00:00:00:01 air-node node 45 offline rssi -60 heard 1000 ms")
        );
        assert!(out.contains("peers-full 0"));
        assert!(out.contains("node none\n"));

        let identity = Identity {
            descriptor: AppDescriptor::new(NAME, 1, 0, 0, 0, 1, 0, 0),
            hardware: (1, 0),
            unique_id: [0; 16],
        };
        let mut board = Board::new(Gateway::new(config, 0), Some(Node::new(40, identity, 0)), 1);
        board.on_air_packet(&peer, announce, -60, 0);
        let line = |b: &Board, now| {
            let mut out = String::new();
            write_stats(&mut out, b, &wire, now).unwrap();
            out.lines()
                .find(|l| l.starts_with("node"))
                .unwrap()
                .to_string()
        };
        assert_eq!(line(&board, 0), "node 40 listening, health ok");
        board.tick(LISTEN_US, false);
        assert_eq!(line(&board, LISTEN_US), "node 40 online, health ok");
        assert_eq!(line(&board, 6_000_000), "node 40 online, health warning");
        board.tick(6_000_000, true);
        assert_eq!(line(&board, 6_000_000), "node 40 online, health error");
    }

    #[test]
    fn writes_the_update_state() {
        use crate::update::{self, Updater};
        use pundercan::dronecan::types::file::{BeginFirmwareUpdateRequest, Path};
        use pundercan::update::confirm::BootFacts;
        let gw = || {
            let config = Config {
                network_id: 1,
                key: [3; 16],
                boot_id: 1,
                node_id: 40,
                sw_version: (0, 1),
                batch_us: 1000,
            };
            Gateway::new(config, 0)
        };
        let identity = Identity {
            descriptor: AppDescriptor::new(NAME, 1, 0, 0, 0, 1, 0, 0),
            hardware: (1, 0),
            unique_id: [0; 16],
        };
        let update_lines = |u: Updater| {
            let board = Board::new(gw(), Some(Node::new(40, identity, 0).with_updater(u)), 1);
            let mut out = String::new();
            write_stats(&mut out, &board, &WireStatus::default(), 0).unwrap();
            out.lines()
                .filter(|l| l.starts_with("update"))
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        let slot = Some(update::slot(0x20_0000, 0x1F_0000));
        let (idle, _) = Updater::new(update::board(true), slot, None, 0);
        assert!(update_lines(idle).is_empty());

        let facts = BootFacts {
            pending: true,
            running_slot: 0x1_0000,
            marker: None,
        };
        let (confirming, _) = Updater::new(update::board(true), slot, Some(facts), 0);
        assert_eq!(
            update_lines(confirming),
            ["update: new image running, not confirmed yet"]
        );

        let req = BeginFirmwareUpdateRequest {
            source_node_id: 10,
            image_file_remote_path: Path { path: "a".into() },
        };
        let (mut running, _) = Updater::new(update::board(true), slot, None, 0);
        running.begin(10, &req);
        assert_eq!(
            update_lines(running),
            ["update: in progress, 0 bytes received"]
        );

        let (mut failed, _) = Updater::new(update::board(true), slot, None, 0);
        failed.begin(10, &req);
        let mut now = 0;
        while failed.in_progress() {
            now += 100;
            failed.poll(now, update::Bus::default(), &mut |_| {});
        }
        assert_eq!(update_lines(failed), ["update: last one failed: Timeout"]);
    }
}
