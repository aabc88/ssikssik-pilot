use super::{Check, State, Status};
use std::{
    net::{IpAddr, UdpSocket},
    time::{Duration, Instant},
};

const ROUTE_INTERVAL: Duration = Duration::from_secs(1);

pub(super) fn outbound_address() -> Option<IpAddr> {
    // UDP connect selects the kernel's source address without sending any
    // packets or DNS queries to these documentation addresses.
    [
        ("0.0.0.0:0", "192.0.2.1:443"),
        ("[::]:0", "[2001:db8::1]:443"),
    ]
    .into_iter()
    .find_map(|(bind, target)| {
        let socket = UdpSocket::bind(bind).ok()?;
        socket.connect(target).ok()?;
        Some(socket.local_addr().ok()?.ip())
    })
}

pub(super) fn github_unreachable(status: &Status) -> bool {
    if !matches!(status.state, State::FetchError) {
        return false;
    }
    let error = status.error.to_ascii_lowercase();
    error.contains("github.com")
        && [
            "resolve host",
            "failed to connect",
            "couldn't connect",
            "timed out",
            "network is unreachable",
        ]
        .iter()
        .any(|message| error.contains(message))
}

// The phone can lose mobile data while Wi-Fi stays connected. Only probe
// TCP after a GitHub transport failure, without sending any repository data.
pub(super) async fn github_reachable() -> bool {
    matches!(
        tokio::time::timeout(
            Duration::from_secs(2),
            tokio::net::TcpStream::connect(("github.com", 443))
        )
        .await,
        Ok(Ok(_))
    )
}

pub(super) struct Schedule {
    address: Option<IpAddr>,
    due: Instant,
    reconnect: Option<Instant>,
    probe_at: Option<Instant>,
}

impl Schedule {
    pub(super) fn new(now: Instant, initial: Duration, address: Option<IpAddr>) -> Self {
        Self {
            address,
            due: now + initial,
            reconnect: None,
            probe_at: Some(now),
        }
    }

    pub(super) fn check(
        &mut self,
        now: Instant,
        current: Option<IpAddr>,
        github_down: bool,
    ) -> Option<Check> {
        if self.address != current {
            self.address = current;
            self.reconnect = current.map(|_| now);
            self.probe_at = Some(now);
        }
        if !github_down {
            self.probe_at = Some(now);
        }
        current?;
        if let Some(started) = self.reconnect {
            return Some(Check::Retry(started));
        }
        (now >= self.due).then_some(Check::Refresh)
    }

    pub(super) fn should_probe(&self, now: Instant) -> bool {
        self.address.is_some() && self.probe_at.is_some_and(|at| now >= at)
    }

    pub(super) fn probed(
        &mut self,
        started: Instant,
        now: Instant,
        reachable: bool,
    ) -> Option<Check> {
        // Allow just one early retry per outage. A concurrent manual check
        // completed after the probe began also satisfies the retry.
        self.probe_at = (!reachable).then_some(now + Duration::from_secs(5));
        self.reconnect = reachable.then_some(started);
        self.reconnect.map(Check::Retry)
    }

    pub(super) fn complete(&mut self, now: Instant, interval: Duration, state: Option<&State>) {
        // Keep the reconnect pending while another job holds the Git lock
        // or the ignition state is still unknown.
        if !matches!(state, Some(State::Busy | State::Onroad)) {
            self.reconnect = None;
        }
        self.due = now + interval;
    }

    pub(super) fn wait(&self, now: Instant) -> Duration {
        if self.address.is_none() {
            return ROUTE_INTERVAL;
        }
        ROUTE_INTERVAL.min(self.due.saturating_duration_since(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD: Duration = Duration::from_secs(60);

    fn status(state: State, error: &str) -> Status {
        let mut result = Status::error(error, 0.0).unwrap();
        result.state = state;
        result
    }

    #[test]
    fn reconnect_ignores_backoff_once_and_waits_for_idle() {
        let now = Instant::now();
        let ip = Some("192.0.2.2".parse().unwrap());
        let mut schedule = Schedule::new(now, PERIOD, None);
        assert!(schedule.check(now, None, false).is_none());
        assert!(matches!(
            schedule.check(now, ip, false),
            Some(Check::Retry(_))
        ));
        for state in [State::Busy, State::Onroad] {
            schedule.complete(now, PERIOD, Some(&state));
            assert!(matches!(
                schedule.check(now, ip, false),
                Some(Check::Retry(_))
            ));
        }
        schedule.complete(now, PERIOD, Some(&State::Ok));
        assert!(schedule.check(now + ROUTE_INTERVAL, ip, false).is_none());
        assert!(matches!(
            schedule.check(now + PERIOD, ip, false),
            Some(Check::Refresh)
        ));
        let ipv6 = Some("2001:db8::2".parse().unwrap());
        assert!(matches!(
            schedule.check(now + PERIOD, ipv6, false),
            Some(Check::Retry(_))
        ));
        assert!(schedule.check(now + PERIOD, None, false).is_none());
        assert_eq!(schedule.wait(now + PERIOD), ROUTE_INTERVAL);
    }

    #[test]
    fn mobile_data_recovery_is_bounded_without_address_change() {
        let now = Instant::now();
        let ip = Some("192.0.2.2".parse().unwrap());
        let mut schedule = Schedule::new(now, PERIOD, ip);
        let failure = status(State::FetchError, "Could not resolve host: github.com");
        assert!(github_unreachable(&failure));
        assert!(!github_unreachable(&status(
            State::FetchError,
            "github.com: repository not found"
        )));
        assert!(!github_unreachable(&status(
            State::FetchError,
            "Could not resolve host: private"
        )));
        assert!(schedule.check(now, ip, true).is_none());
        assert!(schedule.should_probe(now));
        assert!(schedule.probed(now, now, false).is_none());
        assert!(!schedule.should_probe(now + ROUTE_INTERVAL));
        let later = now + Duration::from_secs(5);
        assert!(schedule.should_probe(later));
        assert!(matches!(
            schedule.probed(later, later, true),
            Some(Check::Retry(_))
        ));
        schedule.complete(later, PERIOD, Some(&failure.state));
        assert!(schedule.check(later + ROUTE_INTERVAL, ip, true).is_none());
        assert!(!schedule.should_probe(later + PERIOD));
    }
}
