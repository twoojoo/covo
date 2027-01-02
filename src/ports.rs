//! Which ports the programs in the terminals listen on, as /proc tells. Only those of the
//! user's own processes can be known.

use std::collections::{HashMap, HashSet};
use std::fs;

/// A TCP socket waiting for connections: its number and its port.
type Socket = (u64, u16);

/// Ports of each terminal, looked for again only when something changed.
#[derive(Default)]
pub struct Ports {
    sockets: Vec<Socket>,
    roots: Vec<i32>,
    found: HashMap<i32, Vec<u16>>,
}

impl Ports {
    /// `roots` are the first processes of the terminals. Tells whether to look at `of` again.
    pub fn update(&mut self, roots: Vec<i32>) -> bool {
        let sockets = if roots.is_empty() { Vec::new() } else { listening() };
        if sockets == self.sockets && roots == self.roots {
            return false;
        }
        let automatic = automatic();
        let processes = processes();
        let mut found: HashMap<i32, Vec<u16>> = HashMap::new();
        for pid in processes.keys() {
            if let Some(root) = root_of(*pid, &processes, &roots) {
                // The system picks these for whoever does not care: nothing to open there.
                let ports = held(*pid, &sockets).into_iter().filter(|p| !automatic.contains(p));
                found.entry(root).or_default().extend(ports);
            }
        }
        for ports in found.values_mut() {
            ports.sort();
            ports.dedup();
        }
        *self = Self { sockets, roots, found };
        true
    }

    pub fn of(&self, root: i32) -> Vec<u16> {
        self.found.get(&root).cloned().unwrap_or_default()
    }
}

/// Who has a port.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Holder {
    /// A program of the terminal with this first process.
    Terminal(i32),
    Program(String),
    /// Of another user, or of the system.
    Unknown,
}

pub fn holder(port: u16, roots: &[i32]) -> Holder {
    all(roots).into_iter().find(|(p, _)| *p == port).map_or(Holder::Unknown, |(_, holder)| holder)
}

/// Every port somebody listens on, lowest first. One may have more holders.
pub fn all(roots: &[i32]) -> Vec<(u16, Holder)> {
    let sockets = listening();
    let processes = processes();
    let mut found = Vec::new();
    let mut known = HashSet::new();
    for pid in processes.keys() {
        let ports = held(*pid, &sockets);
        if ports.is_empty() {
            continue;
        }
        let program = || {
            let name = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
            match name.trim() {
                "" => Holder::Unknown,
                name => Holder::Program(name.to_owned()),
            }
        };
        let holder = root_of(*pid, &processes, roots).map_or_else(program, Holder::Terminal);
        known.extend(ports.iter().copied());
        found.extend(ports.into_iter().map(|port| (port, holder.clone())));
    }
    let others = sockets.iter().map(|s| s.1).filter(|port| !known.contains(port));
    found.extend(others.map(|port| (port, Holder::Unknown)));
    found.sort();
    found.dedup();
    found
}

/// Where to reach it: a page for the browser, unless it is a database or the like.
pub fn address(port: u16) -> String {
    match port {
        443 | 8443 => format!("https://localhost:{port}"),
        _ if is_web(port) => format!("http://localhost:{port}"),
        _ => format!("localhost:{port}"),
    }
}

/// Tunnels to several databases often use the numbers next to the usual one.
pub fn is_web(port: u16) -> bool {
    !matches!(
        port,
        21..=23 | 25 | 53 | 110 | 143 | 389 | 465 | 587 | 636 | 993 | 995 | 1433 | 1521 | 1883
            | 2181 | 3306..=3309 | 3389 | 5432..=5449 | 5672 | 5900..=5909 | 6379..=6389 | 6432
            | 9042 | 9092 | 27017..=27019
    )
}

/// The port that a command found busy, from what it printed or, if that has no number, from
/// the command itself. Nothing if it ended for another reason.
pub fn busy(output: &str, command: &str) -> Option<u16> {
    let taken: HashSet<_> = listening().into_iter().map(|s| s.1).collect();
    busy_among(output, command, |port| taken.contains(&port))
}

fn busy_among(output: &str, command: &str, taken: impl Fn(u16) -> bool) -> Option<u16> {
    let says = |line: &&str| {
        let line = line.to_lowercase();
        ["eaddrinuse", "already in use", "already allocated"].iter().any(|w| line.contains(w))
    };
    let lines: Vec<_> = output.lines().filter(says).collect();
    if lines.is_empty() {
        return None;
    }
    lines.into_iter().rev().chain([command]).flat_map(numbers).find(|port| taken(*port))
}

fn numbers(text: &str) -> impl Iterator<Item = u16> {
    text.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).filter(|n| *n > 0)
}

fn listening() -> Vec<Socket> {
    let mut sockets: Vec<_> = ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .filter_map(|path| fs::read_to_string(path).ok())
        .flat_map(|text| text.lines().filter_map(parse).collect::<Vec<_>>())
        .collect();
    sockets.sort();
    sockets
}

fn parse(line: &str) -> Option<Socket> {
    let fields: Vec<_> = line.split_whitespace().collect();
    // 0A is LISTEN.
    if *fields.get(3)? != "0A" {
        return None;
    }
    let port = u16::from_str_radix(fields[1].rsplit_once(':')?.1, 16).ok()?;
    Some((fields.get(9)?.parse().ok()?, port))
}

/// The range that the system picks from when a program asks for any port.
fn automatic() -> std::ops::RangeInclusive<u16> {
    let text = fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range").unwrap_or_default();
    let mut ends = text.split_whitespace().filter_map(|n| n.parse().ok());
    ends.next().unwrap_or(32768)..=ends.next().unwrap_or(60999)
}

/// Parent and session of every process.
fn processes() -> HashMap<i32, (i32, i32)> {
    let Ok(all) = fs::read_dir("/proc") else { return HashMap::new() };
    let pids = all.flatten().filter_map(|p| p.file_name().to_str()?.parse::<i32>().ok());
    pids.filter_map(|pid| {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The name may contain anything, parentheses included.
        let mut fields = stat.rsplit_once(')')?.1.split_whitespace().skip(1);
        let parent = fields.next()?.parse().ok()?;
        Some((pid, (parent, fields.nth(1)?.parse().ok()?)))
    })
    .collect()
}

/// By session, which outlives the parent, or by parent, for those with their own session.
fn root_of(pid: i32, processes: &HashMap<i32, (i32, i32)>, roots: &[i32]) -> Option<i32> {
    let mut at = pid;
    // Numbers are reused: the list may even have a loop.
    for _ in 0..64 {
        let (parent, session) = *processes.get(&at)?;
        if let Some(root) = roots.iter().find(|r| **r == at || **r == session) {
            return Some(*root);
        }
        at = parent;
    }
    None
}

fn held(pid: i32, sockets: &[Socket]) -> Vec<u16> {
    let Ok(files) = fs::read_dir(format!("/proc/{pid}/fd")) else { return Vec::new() };
    let numbers = files.flatten().filter_map(|file| {
        let target = fs::read_link(file.path()).ok()?;
        target.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')?.parse::<u64>().ok()
    });
    numbers.filter_map(|n| Some(sockets.iter().find(|s| s.0 == n)?.1)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn sockets() {
        let line = "   0: 0100007F:1435 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 27183 1 0 100 0 0 10 0";
        assert_eq!(parse(line), Some((27183, 5173)));
        assert_eq!(parse(&line.replace(" 0A ", " 01 ")), None);
        let six = "   1: 00000000000000000000000000000000:0BB8 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 99 1";
        assert_eq!(parse(six), Some((99, 3000)));
        assert_eq!(parse("  sl  local_address rem_address   st tx_queue rx_queue tr"), None);
    }

    #[test]
    fn busy_ports() {
        let busy = |output: &str, command: &str| {
            busy_among(output, command, |p| [3000, 8000, 5432].contains(&p))
        };
        let node = "Error: listen EADDRINUSE: address already in use :::3000\n    at Server.listen (node:net:1940:5)";
        assert_eq!(busy(node, "npm start"), Some(3000));
        assert_eq!(busy("bind [127.0.0.1]:5432: Address already in use", ""), Some(5432));
        assert_eq!(busy("Port 3000 is already in use", ""), Some(3000));
        // Python does not say which.
        let python = "OSError: [Errno 98] Address already in use";
        assert_eq!(busy(python, "python3 -m http.server 8000"), Some(8000));
        assert_eq!(busy(python, "./serve"), None);
        // Free again by now, or about something else.
        assert_eq!(busy("port 4000 already in use", ""), None);
        assert_eq!(busy("cannot connect to localhost:3000", "serve 8000"), None);
    }

    #[test]
    fn finds_this_process() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let me = std::process::id() as i32;
        assert_eq!(holder(port, &[me]), Holder::Terminal(me));
        assert!(matches!(holder(port, &[]), Holder::Program(_)));
        assert!(all(&[]).iter().any(|(p, _)| *p == port));
        let mut ports = Ports::default();
        assert!(ports.update(vec![me]));
        // Picked by the system, so not worth showing.
        assert!(!ports.of(me).contains(&port));
    }

    #[test]
    fn addresses() {
        assert_eq!(address(5173), "http://localhost:5173");
        assert_eq!(address(8443), "https://localhost:8443");
        assert_eq!(address(5436), "localhost:5436");
    }

    #[test]
    fn families() {
        // 10 is a terminal; 12 left its session, 13 lost its parent.
        let all = HashMap::from([(1, (0, 1)), (10, (1, 10)), (11, (10, 10)), (12, (11, 12)), (13, (1, 10)), (20, (1, 20))]);
        let of = |pid| root_of(pid, &all, &[10]);
        assert_eq!([of(10), of(11), of(12), of(13)], [Some(10); 4]);
        assert_eq!((of(20), of(1), of(99)), (None, None, None));
    }
}
