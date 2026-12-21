//! A simulated droid: several gateways, each on its own wire, joined by a lossy air. Checks the
//! forwarding rules end to end (docs/firmware.md, "Forwarding rules").

use wcan_core::frame::Frame;
use wcan_core::gateway::{Config, Gateway, Outgoing, Stats};
use wcan_core::peers::Mac;
use wcan_core::protocol::MAX_PAYLOAD;

const NET: u32 = 0x5EED_0001;
const STEP_US: u64 = 100;

struct Board {
    mac: Mac,
    wire: usize,
    gateway: Gateway,
}

/// A packet on its way: from board, to board, payload.
type InFlight = (usize, usize, Vec<u8>);

/// Decides whether a packet from one board reaches another (true = lost).
type LoseFn = Box<dyn FnMut(usize, usize, &[u8]) -> bool>;

struct Sim {
    boards: Vec<Board>,
    /// Every frame seen on each wire, in order.
    wires: Vec<Vec<Frame>>,
    now: u64,
    lose: LoseFn,
}

fn mac(n: usize) -> Mac {
    [0x02, 0, 0, 0, 0, n as u8 + 1]
}

impl Sim {
    /// One board per entry of `wires`, giving its wire; every board peers with every other.
    fn new(wires: &[usize]) -> Self {
        Self::with_networks(&wires.iter().map(|&w| (w, NET)).collect::<Vec<_>>())
    }

    fn with_networks(boards: &[(usize, u32)]) -> Self {
        let macs: Vec<Mac> = (0..boards.len()).map(mac).collect();
        let boards: Vec<Board> = boards
            .iter()
            .enumerate()
            .map(|(i, &(wire, network_id))| {
                let peers: Vec<Mac> = macs.iter().copied().filter(|m| *m != macs[i]).collect();
                let config = Config {
                    network_id,
                    boot_id: 0x100 + i as u16,
                    node_id: 40 + i as u8,
                    sw_version: (0, 1),
                    batch_us: 1000,
                };
                Board {
                    mac: macs[i],
                    wire,
                    gateway: Gateway::new(config, &peers, 0).unwrap(),
                }
            })
            .collect();
        let wire_count = boards.iter().map(|b| b.wire).max().unwrap() + 1;
        Self {
            boards,
            wires: vec![Vec::new(); wire_count],
            now: 0,
            lose: Box::new(|_, _, _| false),
        }
    }

    /// A node on `wire` sends `frame`: every gateway on that wire hears it.
    fn send(&mut self, wire: usize, frame: Frame) {
        self.wires[wire].push(frame);
        for b in self.boards.iter_mut().filter(|b| b.wire == wire) {
            b.gateway.on_wire_frame(frame, self.now);
        }
    }

    fn step(&mut self) {
        let mut flying: Vec<InFlight> = Vec::new();
        for i in 0..self.boards.len() {
            let mut buf = [0; MAX_PAYLOAD];
            while let Some(out) = self.boards[i].gateway.poll_air(self.now, &mut buf) {
                match out {
                    Outgoing::Hello(n) => {
                        for j in (0..self.boards.len()).filter(|&j| j != i) {
                            flying.push((i, j, buf[..n].to_vec()));
                        }
                    }
                    Outgoing::Frames(n) => {
                        let dest: Vec<Mac> = self.boards[i]
                            .gateway
                            .online_peers(self.now)
                            .copied()
                            .collect();
                        for m in dest {
                            let j = self.boards.iter().position(|b| b.mac == m).unwrap();
                            flying.push((i, j, buf[..n].to_vec()));
                        }
                    }
                }
            }
        }
        for (i, j, payload) in flying {
            if (self.lose)(i, j, &payload) {
                continue;
            }
            let from = self.boards[i].mac;
            self.boards[j]
                .gateway
                .on_air_packet(&from, &payload, -55, self.now);
        }
        for i in 0..self.boards.len() {
            while let Some(f) = self.boards[i].gateway.next_wire_frame(self.now) {
                let wire = self.boards[i].wire;
                self.wires[wire].push(f);
                // Every other controller on the wire hears it; the sender doesn't.
                for (j, b) in self.boards.iter_mut().enumerate() {
                    if j != i && b.wire == wire {
                        b.gateway.on_wire_frame(f, self.now);
                    }
                }
            }
        }
        self.now += STEP_US;
    }

    fn run_for(&mut self, us: u64) {
        let end = self.now + us;
        while self.now < end {
            self.step();
        }
    }

    /// Long enough for every board's boot HELLO to bring its peers online.
    fn settle(&mut self) {
        self.run_for(10 * STEP_US);
    }

    fn stats(&self, board: usize) -> Stats {
        self.boards[board].gateway.stats()
    }
}

fn frame(n: u32) -> Frame {
    Frame::data(24 << 24 | 0x1000 | n, true, &n.to_le_bytes()).unwrap()
}

#[test]
fn every_frame_reaches_every_other_wire_once() {
    // Body, dome plate, dome.
    let mut sim = Sim::new(&[0, 1, 2]);
    sim.settle();
    for n in 0..5 {
        sim.send(0, frame(n));
        sim.send(2, frame(100 + n));
    }
    sim.run_for(20_000);
    let on = |w: usize| sim.wires[w].clone();
    let from_body: Vec<Frame> = (0..5).map(frame).collect();
    let from_dome: Vec<Frame> = (100..105).map(frame).collect();
    let only = |wire: &[Frame], set: &[Frame]| -> Vec<Frame> {
        wire.iter().copied().filter(|f| set.contains(f)).collect()
    };
    // The dome plate gets both, each once and in order.
    assert_eq!(only(&on(1), &from_body), from_body);
    assert_eq!(only(&on(1), &from_dome), from_dome);
    // Each end gets the other's, and nothing of its own comes back.
    assert_eq!(only(&on(2), &from_body), from_body);
    assert_eq!(only(&on(0), &from_dome), from_dome);
    assert_eq!(
        only(&on(0), &from_body),
        from_body,
        "no echo on the body bus"
    );
    assert_eq!(
        only(&on(2), &from_dome),
        from_dome,
        "no echo on the dome bus"
    );
    for b in 0..3 {
        assert_eq!(sim.stats(b).loop_suspect, 0);
        assert_eq!(sim.stats(b).frames_to_air, 5 * (b != 1) as u32);
    }
}

#[test]
fn a_long_stream_keeps_its_order_across_packets() {
    let mut sim = Sim::new(&[0, 1]);
    sim.settle();
    let sent: Vec<Frame> = (0..60).map(frame).collect();
    for f in &sent {
        sim.send(0, *f);
    }
    sim.run_for(20_000);
    assert_eq!(sim.wires[1], sent);
    assert_eq!(sim.stats(1).frames_from_air, 60);
}

#[test]
fn an_urgent_frame_crosses_without_waiting_for_the_window() {
    let mut sim = Sim::new(&[0, 1]);
    sim.settle();
    let urgent = Frame::data(8 << 24 | 0x77, true, &[1]).unwrap();
    sim.send(0, urgent);
    sim.step();
    assert_eq!(sim.wires[1], [urgent]);
    let routine = frame(1);
    sim.send(0, routine);
    sim.run_for(500);
    assert_eq!(
        sim.wires[1],
        [urgent],
        "a routine frame waits for the 1 ms window"
    );
    sim.run_for(1000);
    assert_eq!(sim.wires[1], [urgent, routine]);
}

#[test]
fn lost_packets_are_counted_per_peer() {
    let mut sim = Sim::new(&[0, 1, 2]);
    sim.settle();
    // Lose every other FRAMES packet from the body (board 0) to the dome (board 2).
    let mut count = 0;
    sim.lose = Box::new(move |from, to, payload| {
        let frames = payload[3] == 0;
        if from == 0 && to == 2 && frames {
            count += 1;
            return count % 2 == 0;
        }
        false
    });
    for n in 0..6 {
        sim.send(0, frame(n));
        sim.run_for(2000); // one packet each
    }
    assert_eq!(sim.wires[1].len(), 6, "the dome plate got every frame");
    assert_eq!(sim.wires[2].len(), 3, "the dome got every other one");
    let body = sim.boards[2]
        .gateway
        .peers()
        .find(|p| p.mac == mac(0))
        .unwrap();
    assert_eq!(
        body.stats.packets_lost, 2,
        "the gap before the last packet isn't seen yet"
    );
}

#[test]
fn a_second_gateway_on_one_wire_is_caught_and_does_not_loop() {
    // Boards 1 and 2 are both on wire 1: a wiring fault. Both get the body's frame in the same
    // step; whichever puts it on the wire first, the other cancels its queued copy.
    let mut sim = Sim::new(&[0, 1, 1]);
    sim.settle();
    sim.send(0, frame(1));
    sim.run_for(20_000);
    assert_eq!(sim.wires[1], [frame(1)]);
    assert_eq!(sim.wires[0], [frame(1)], "no echo on the body bus");
    assert!(sim.stats(1).loop_suspect + sim.stats(2).loop_suspect >= 1);
    sim.run_for(200_000);
    assert_eq!(sim.wires[1].len(), 1, "no loop");
}

#[test]
fn a_second_gateway_that_hears_the_wire_first_does_not_loop() {
    // Board 2 never gets the body's packet over the air, so it first hears the frame on its wire
    // (from board 1) and forwards it, as it would any local frame. Everyone else recognises it.
    let mut sim = Sim::new(&[0, 1, 1]);
    sim.settle();
    sim.lose = Box::new(|from, to, payload| from == 0 && to == 2 && payload[3] == 0);
    sim.send(0, frame(1));
    sim.run_for(200_000);
    assert_eq!(sim.wires[1], [frame(1)]);
    assert_eq!(
        sim.wires[0],
        [frame(1)],
        "the body drops its own frame coming back"
    );
    assert_eq!(sim.stats(0).loop_suspect, 1);
    assert_eq!(
        sim.stats(1).loop_suspect,
        1,
        "board 1 already put it on the wire"
    );
}

#[test]
fn a_wire_with_two_gateways_still_sends_each_frame_once() {
    let mut sim = Sim::new(&[0, 1, 1]);
    sim.settle();
    sim.send(1, frame(7));
    sim.run_for(200_000);
    assert_eq!(
        sim.wires[0],
        [frame(7)],
        "the second copy from the air is dropped"
    );
    assert_eq!(sim.wires[1], [frame(7)]);
}

#[test]
fn another_droids_network_is_ignored() {
    let mut sim = Sim::with_networks(&[(0, NET), (1, NET + 1)]);
    sim.settle();
    sim.send(0, frame(1));
    sim.run_for(20_000);
    assert!(sim.wires[1].is_empty());
    assert!(sim.stats(1).packets_rejected > 0);
    assert_eq!(sim.stats(0).frames_no_peer, 1, "board 0 never saw a peer");
}

#[test]
fn the_link_survives_a_peer_restarting() {
    let mut sim = Sim::new(&[0, 1]);
    sim.settle();
    sim.send(0, frame(1));
    sim.run_for(5000);
    // Board 0 reboots: a new gateway with a new boot ID, sequence starting over.
    let peers = [mac(1)];
    let config = Config {
        network_id: NET,
        boot_id: 0xABCD,
        node_id: 40,
        sw_version: (0, 1),
        batch_us: 1000,
    };
    sim.boards[0].gateway = Gateway::new(config, &peers, sim.now).unwrap();
    sim.settle();
    sim.send(0, frame(2));
    sim.run_for(5000);
    assert_eq!(sim.wires[1], [frame(1), frame(2)]);
    let board0 = sim.boards[1].gateway.peers().next().unwrap();
    assert_eq!(board0.stats.packets_duplicate, 0);
}
