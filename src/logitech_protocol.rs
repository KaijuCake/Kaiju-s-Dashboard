//! Battery-only HID++ codec. Original implementation of the publicly documented
//! protocol; no copied driver code. Transport must verify Logitech HID++
//! collection identity and use serialized, bounded exchanges (never retries).
//!
//! Frame and Root:
//! https://github.com/Logitech/cpg-docs/blob/master/hidpp20/README.rst
//! https://github.com/Logitech/cpg-docs/blob/master/hidpp20/features/0x0000-IRoot.rst
//! Legacy battery: Logitech HID++ 2.0 draft, 2012-06-04, pp. 9–10:
//! https://lekensteyn.nl/files/logitech/logitech_hidpp_2.0_specification_draft_2012-06-04.pdf
//! Unified battery, voltage getter and error envelope (independent public wire documentation):
//! https://openlogi.org/hidpp/features/x1004-unified-battery
//! https://openlogi.org/hidpp/features/x1001-battery-voltage
//! https://openlogi.org/hidpp
//! Only these getters are reachable. No arbitrary command constructor,
//! HID++ 1.0 register access, pairing, event subscription or setting writes.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Direct,
    ReceiverSlot(u8),
}
impl Target {
    fn index(self) -> Option<u8> {
        match self {
            Self::Direct => Some(0xff),
            // Receiver family and populated slot must be independently verified
            // by the transport/caller. Codec never sweeps receiver slots.
            Self::ReceiverSlot(slot @ 1..=6) => Some(slot),
            Self::ReceiverSlot(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Report {
    Short,
    Long,
}
impl Report {
    fn id(self) -> u8 {
        match self {
            Self::Short => 0x10,
            Self::Long => 0x11,
        }
    }
    fn len(self) -> usize {
        match self {
            Self::Short => 7,
            Self::Long => 20,
        }
    }
    fn exact(report: &[u8]) -> bool {
        matches!(
            (report.first(), report.len()),
            (Some(0x10), 7) | (Some(0x11), 20)
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyMatch {
    Unmatched,
    Error(u8),
    Matched,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    bytes: [u8; 20],
    report: Report,
    ping: Option<u8>,
}
impl Request {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.report.len()]
    }
    /// A response can legitimately use a different report length than its
    /// request, but must itself be a complete exact short/long HID++ report.
    /// Unsolicited events, stale software IDs, incorrect ping echoes and
    /// reports directed at other receiver slots are never accepted.
    pub fn classify(&self, response: &[u8]) -> ReplyMatch {
        if !Report::exact(response) || response[1] != self.bytes[1] {
            return ReplyMatch::Unmatched;
        }
        // HID++ 2.0 errors echo original feature and function/software ID.
        // The older 1.0 envelope can be received only during version probing.
        if (response[2] == 0xff || (self.ping.is_some() && response[2] == 0x8f))
            && response[3] == self.bytes[2]
            && response[4] == self.bytes[3]
        {
            return ReplyMatch::Error(response[5]);
        }
        if response[2..4] != self.bytes[2..4] || self.ping.is_some_and(|ping| response[6] != ping) {
            return ReplyMatch::Unmatched;
        }
        ReplyMatch::Matched
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryReading {
    pub percent: Option<u8>,
    pub charging: Option<bool>,
    /// A live voltage-derived estimate, never a reported percentage.
    pub estimated: bool,
    pub voltage_mv: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeError {
    InvalidTarget,
    InvalidNonce,
    NoReply,
    Protocol(u8),
    Unmatched,
    UnsupportedProtocol,
    InvalidResponse,
}

/// An HID++ probe issues at most seven sequential requests to one confirmed
/// target. Software IDs never repeat in a probe, and the caller supplies a
/// fresh nonzero nonce across probes. A failed exchange aborts immediately;
/// do not continue probing after a timeout/collision without a fresh session.
/// The callback must implement the I/O deadline and ignore unmatched reports,
/// returning an exact matched report or error, or None if the deadline expires.
pub fn probe<F>(
    target: Target,
    report: Report,
    nonce: u8,
    exchange: F,
) -> Result<Option<BatteryReading>, ProbeError>
where
    F: FnMut(&Request) -> Option<Vec<u8>>,
{
    let ping_report = if matches!(target, Target::ReceiverSlot(_)) {
        Report::Short
    } else {
        report
    };
    probe_with_ping_report(target, report, ping_report, nonce, exchange)
}

/// Select the ping report from the independently validated transport rather
/// than assuming all receivers use the same report length. A long nonce ping
/// is observed on Windows for C539 + G903 HERO (PeriHub issue #115).
pub fn probe_with_ping_report<F>(
    target: Target,
    report: Report,
    ping_report: Report,
    nonce: u8,
    mut exchange: F,
) -> Result<Option<BatteryReading>, ProbeError>
where
    F: FnMut(&Request) -> Option<Vec<u8>>,
{
    let target = target.index().ok_or(ProbeError::InvalidTarget)?;
    if nonce == 0 {
        return Err(ProbeError::InvalidNonce);
    }
    // Nonzero software IDs, rotated between requests. ID 0 is reserved for
    // unsolicited notifications. Never put multiple requests in flight.
    let mut step = 0u8;
    let mut query = |feature: u8, function: u8, parameters: [u8; 3], ping: Option<u8>| {
        let software_id = (nonce.wrapping_sub(1) % 15 + step) % 15 + 1;
        step += 1;
        let mut bytes = [0; 20];
        bytes[..7].copy_from_slice(&[
            report.id(),
            target,
            feature,
            function << 4 | software_id,
            parameters[0],
            parameters[1],
            parameters[2],
        ]);
        let request_report = if ping.is_some() { ping_report } else { report };
        bytes[0] = request_report.id();
        let request = Request {
            bytes,
            report: request_report,
            ping,
        };
        let reply = exchange(&request).ok_or(ProbeError::NoReply)?;
        match request.classify(&reply) {
            ReplyMatch::Unmatched => Err(ProbeError::Unmatched),
            ReplyMatch::Error(code) => Err(ProbeError::Protocol(code)),
            ReplyMatch::Matched => Ok([reply[4], reply[5], reply[6]]),
        }
    };
    // Require a current, echoed protocol ping before querying any feature.
    let version = query(0, 1, [0, 0, nonce], Some(nonce))?;
    if !matches!(version[0], 2 | 4) {
        return Err(ProbeError::UnsupportedProtocol);
    }
    let feature = |p: [u8; 3]| -> Option<u8> {
        // Bit 6 hidden, bit 5 engineering/internal. Obsolete is explicitly
        // backward-compatible, so 0x1000 can still be read. 0 and FF are
        // reserved (not found and error envelope).
        (p[0] != 0 && p[0] != 0xff && p[1] & 0x60 == 0).then_some(p[0])
    };

    let mut coarse = None;
    if let Some(index) = feature(query(0, 0, [0x10, 0x04, 0], None)?) {
        let caps = query(index, 0, [0; 3], None)?;
        let status = query(index, 1, [0; 3], None)?;
        let reading = unified_battery(caps, status);
        if reading.percent.is_some() {
            return Ok(Some(reading));
        }
        coarse = Some(reading);
        // A coarse device can optionally expose legacy mileage as well. Only
        // query that feature when gauge support is absent, not on an invalid
        // status or a failed command.
        if caps[1] & 0x02 != 0 {
            return Ok(coarse);
        }
    }
    if let Some(index) = feature(query(0, 0, [0x10, 0x00, 0], None)?) {
        let caps = query(index, 1, [0; 3], None)?;
        let status = query(index, 0, [0; 3], None)?;
        let reading = legacy_battery(caps, status)?;
        if reading.percent.is_some() || coarse.is_none() {
            return Ok(Some(reading));
        }
    }
    // The original G903 (4067) and HERO (4087), among other G devices,
    // expose neither percentage feature. Only discover/read voltage when
    // both percentage features are absent; never mask an invalid live
    // percentage response or timeout with an estimate.
    if coarse.is_none()
        && let Some(index) = feature(query(0, 0, [0x10, 0x01, 0], None)?)
    {
        return Ok(Some(voltage_battery(query(index, 0, [0; 3], None)?)?));
    }
    Ok(coarse)
}

fn unified_battery(caps: [u8; 3], status: [u8; 3]) -> BatteryReading {
    // Public independent references disagree about status 4 (slow charging
    // versus error). We intentionally do not classify it, or later values.
    let charging = match status[2] {
        0 | 3 => Some(false),
        1 | 2 => Some(true),
        _ => None,
    };
    let percent = (caps[1] & 2 != 0 && status[0] <= 100 && charging.is_some()).then_some(status[0]);
    BatteryReading {
        percent,
        charging,
        estimated: false,
        voltage_mv: None,
    }
}

fn legacy_battery(caps: [u8; 3], status: [u8; 3]) -> Result<BatteryReading, ProbeError> {
    if !(2..=100).contains(&caps[0]) || status[0] > 100 || status[1] > status[0] {
        return Err(ProbeError::InvalidResponse);
    }
    let charging = match status[2] {
        0 | 3 => Some(false),
        1 | 2 | 4 => Some(true),
        _ => None,
    };
    // Original vendor spec: 0 is not a known percentage. Coarse level
    // buckets are not quantitative. Only the explicit mileage capability
    // with >=10 levels qualifies; never derive 100 from "full".
    let percent = (caps[0] >= 10 && caps[1] & 2 != 0 && status[0] > 0 && charging.is_some())
        .then_some(status[0]);
    Ok(BatteryReading {
        percent,
        charging,
        estimated: false,
        voltage_mv: None,
    })
}

// 0x1001 returns a measured millivolt value, not a state-of-charge byte.
// This conservative single-cell approximation uses rounded landmarks of
// the publicly reported G-series LiPo discharge calibration:
// https://github.com/pwr-Solaar/Solaar/issues/724
// https://openlogi.org/hidpp/features/x1001-battery-voltage
// It rounds to 5% so display precision does not imply measurement precision.
fn voltage_battery(data: [u8; 3]) -> Result<BatteryReading, ProbeError> {
    let mv = u16::from_be_bytes([data[0], data[1]]);
    // Reject missing/sentinel or out-of-family voltage instead of clamping
    // arbitrary payloads to plausible battery values.
    if !(3300..=4300).contains(&mv) {
        return Err(ProbeError::InvalidResponse);
    }
    let flags = data[2];
    let charging = if flags & 0x80 == 0 {
        Some(false)
    } else {
        match flags & 7 {
            0 => Some(true),
            1 | 2 => Some(false),
            _ => None,
        }
    };
    // Overly precise readings are misleading, especially on external power.
    // A confirmed full status is stronger evidence than a generic curve.
    // The firmware's critical flag takes priority if flags conflict.
    const LANDMARKS: [(u16, u16); 7] = [
        (3500, 0),
        (3670, 10),
        (3750, 30),
        (3810, 50),
        (3920, 70),
        (4070, 90),
        (4190, 100),
    ];
    let bounded = mv.clamp(LANDMARKS[0].0, LANDMARKS[6].0);
    let percent = LANDMARKS
        .windows(2)
        .find_map(|bounds| {
            let [(lo, lp), (hi, hp)] = [bounds[0], bounds[1]];
            if (lo..=hi).contains(&bounded) {
                let span = hi - lo;
                let estimate = lp + ((bounded - lo) * (hp - lp) + span / 2) / span;
                Some(((estimate + 2) / 5 * 5) as u8)
            } else {
                None
            }
        })
        .ok_or(ProbeError::InvalidResponse)?;
    // Charging status and measured voltage are independent fields. An
    // undefined external-power status cannot assert charging, but does not
    // invalidate an in-range voltage; the marked estimate remains useful.
    let percent = if flags & 0x20 != 0 {
        percent.min(10)
    } else if flags & 0x87 == 0x81 {
        100
    } else {
        percent
    };
    Ok(BatteryReading {
        percent: Some(percent),
        charging,
        estimated: true,
        voltage_mv: Some(mv),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(request: &Request, payload: [u8; 3]) -> Vec<u8> {
        let mut response = vec![0; 20];
        response[..4].copy_from_slice(&request.bytes()[..4]);
        response[0] = 0x11;
        response[4..7].copy_from_slice(&payload);
        response
    }

    #[test]
    fn unified_sequence_exact_wire_getters_only() {
        let mut sent = Vec::new();
        let reading = probe(Target::Direct, Report::Long, 9, |request| {
            sent.push(request.bytes().to_vec());
            let payload = match sent.len() {
                1 => [4, 0, 9],
                2 => [0x22, 0, 1],
                3 => [0x0f, 0x03, 0],
                4 => [83, 4, 1],
                _ => panic!("unexpected request"),
            };
            Some(response(request, payload))
        })
        .unwrap()
        .unwrap();
        assert_eq!(
            reading,
            BatteryReading {
                percent: Some(83),
                charging: Some(true),
                estimated: false,
                voltage_mv: None,
            }
        );
        assert_eq!(&sent[0][..7], &[0x11, 0xff, 0, 0x19, 0, 0, 9]);
        assert_eq!(&sent[1][..7], &[0x11, 0xff, 0, 0x0a, 0x10, 0x04, 0]);
        assert_eq!(&sent[2][..7], &[0x11, 0xff, 0x22, 0x0b, 0, 0, 0]);
        assert_eq!(&sent[3][..7], &[0x11, 0xff, 0x22, 0x1c, 0, 0, 0]);
    }

    #[test]
    fn legacy_wire_sequence_and_no_bucket_or_zero_fabrication() {
        for (caps, status, expected) in [
            ([20, 2, 0], [50, 40, 0], Some(50)),
            ([20, 0, 0], [50, 40, 0], None),
            ([4, 2, 0], [50, 40, 0], None),
            ([20, 2, 0], [0, 0, 3], None),
        ] {
            let mut sent = Vec::new();
            let reading = probe(Target::ReceiverSlot(3), Report::Short, 1, |request| {
                sent.push(request.bytes().to_vec());
                let payload = match sent.len() {
                    1 => [2, 0, 1],
                    2 => [0; 3],
                    3 => [0x14, 0, 0],
                    4 => caps,
                    5 => status,
                    _ => panic!("unexpected request"),
                };
                Some(response(request, payload))
            })
            .unwrap()
            .unwrap();
            assert_eq!(reading.percent, expected);
            assert_eq!(sent[2][4..7], [0x10, 0, 0]);
            assert_eq!(sent[3][2], 0x14);
            assert_eq!(sent[3][3] >> 4, 1);
            assert_eq!(sent[4][3] >> 4, 0);
            assert!(
                sent.iter()
                    .all(|r| r[0] == 0x10 && r[1] == 3 && r.len() == 7)
            );
        }
    }

    #[test]
    fn coarse_unified_fallback_stays_bounded_and_rejects_delayed_response() {
        let mut calls = 0;
        let mut previous: Option<Vec<u8>> = None;
        let reading = probe(Target::Direct, Report::Long, 14, |request| {
            calls += 1;
            if let Some(old) = previous.take() {
                assert_eq!(request.classify(&old), ReplyMatch::Unmatched);
            }
            let payload = match calls {
                1 => [4, 0, 14],
                2 => [5, 0, 1],
                3 => [15, 1, 0],
                4 => [0, 4, 0],
                5 => [6, 0x80, 1], // obsolete legacy feature still readable
                6 => [20, 2, 0],
                7 => [45, 30, 0],
                _ => panic!("unbounded probe"),
            };
            let reply = response(request, payload);
            previous = Some(reply.clone());
            Some(reply)
        })
        .unwrap()
        .unwrap();
        assert_eq!(calls, 7);
        assert_eq!(reading.percent, Some(45));
    }

    #[test]
    fn hidden_engineering_and_reserved_feature_indices_are_not_called() {
        for feature in [[5, 0x40, 0], [5, 0x20, 0], [0xff, 0, 0], [0, 0, 0]] {
            let mut calls = 0;
            assert_eq!(
                probe(Target::Direct, Report::Long, 8, |request| {
                    calls += 1;
                    assert_eq!(request.bytes()[2], 0);
                    Some(response(
                        request,
                        if calls == 1 { [4, 0, 8] } else { feature },
                    ))
                })
                .unwrap(),
                None
            );
            assert_eq!(calls, 4);
        }
    }

    #[test]
    fn other_receiver_uses_short_ping_then_long_read_only_getters() {
        let mut sent = Vec::new();
        let reading = probe(Target::ReceiverSlot(1), Report::Long, 7, |request| {
            sent.push(request.bytes().to_vec());
            let payload = match sent.len() {
                1 => [4, 2, 7],
                2 | 3 => [0; 3],      // no 0x1004 or 0x1000
                4 => [6, 0, 2],       // G903 HERO voltage feature v2
                5 => [0x0e, 0xdd, 0], // 3805 mV, on battery
                _ => panic!("unexpected request"),
            };
            Some(response(request, payload))
        })
        .unwrap()
        .unwrap();
        assert_eq!(
            reading,
            BatteryReading {
                percent: Some(50),
                charging: Some(false),
                estimated: true,
                voltage_mv: Some(3805),
            }
        );
        assert_eq!(sent[0], [0x10, 1, 0, 0x17, 0, 0, 7]);
        assert_eq!(&sent[3][..7], &[0x11, 1, 0, 0x0a, 0x10, 1, 0]);
        assert_eq!(&sent[4][..7], &[0x11, 1, 6, 0x0b, 0, 0, 0]);
        assert!(sent[1..].iter().all(|r| r.len() == 20 && r[1] == 1));
    }

    #[test]
    fn c539_g903_windows_long_ping_then_voltage_getters() {
        // The Windows capture in PeriHub #115 reports the exact long ping
        // 11 01 00 1b 00 00 5a and 04 02 5a response. Use a test nonce
        // and current software ID while preserving that report framing.
        let mut sent = Vec::new();
        let reading = probe_with_ping_report(
            Target::ReceiverSlot(1),
            Report::Long,
            Report::Long,
            0x5a,
            |req| {
                sent.push(req.bytes().to_vec());
                let payload = match sent.len() {
                    1 => [4, 2, 0x5a],
                    2 | 3 => [0; 3],
                    4 => [6, 0, 2],
                    5 => [0x0e, 0xdd, 0],
                    _ => panic!("unexpected request"),
                };
                Some(response(req, payload))
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(reading.percent, Some(50));
        assert!(reading.estimated);
        assert!(sent.iter().all(|r| r.len() == 20 && r[..2] == [0x11, 1]));
        assert_eq!(&sent[0][..7], &[0x11, 1, 0, 0x1f, 0, 0, 0x5a]);
        assert_eq!(&sent[3][4..7], &[0x10, 0x01, 0]);
        let mut calls = 0;
        let failed = probe_with_ping_report(
            Target::ReceiverSlot(1),
            Report::Long,
            Report::Long,
            5,
            |req| {
                calls += 1;
                Some(response(req, [4, 2, 6]))
            },
        );
        assert_eq!(failed, Err(ProbeError::Unmatched));
        assert_eq!(calls, 1);
    }

    #[test]
    fn voltage_estimate_is_bounded_quantized_monotonic_and_explicit() {
        let mut last = 0;
        for mv in 3300u16..=4300 {
            let [hi, lo] = mv.to_be_bytes();
            let r = voltage_battery([hi, lo, 0]).unwrap();
            let p = r.percent.unwrap();
            assert!(r.estimated && p >= last && p <= 100 && p % 5 == 0);
            last = p;
        }
        for mv in [0u16, 3299, 4301, u16::MAX] {
            let [hi, lo] = mv.to_be_bytes();
            assert_eq!(
                voltage_battery([hi, lo, 0]),
                Err(ProbeError::InvalidResponse)
            );
        }
        assert_eq!(
            voltage_battery([0x0e, 0xdd, 0x80]).unwrap().charging,
            Some(true)
        );
        let unknown_charge = voltage_battery([0x0e, 0xdd, 0x83]).unwrap();
        assert_eq!(unknown_charge.percent, Some(50));
        assert_eq!(unknown_charge.charging, None);
        assert!(unknown_charge.estimated);
        assert_eq!(unknown_charge.voltage_mv, Some(3805));
        let full = voltage_battery([0x0e, 0xdd, 0x81]).unwrap();
        assert_eq!((full.percent, full.charging), (Some(100), Some(false)));
        assert_eq!(
            voltage_battery([0x0e, 0xdd, 0xa1]).unwrap().percent,
            Some(10)
        );
        assert_eq!(
            voltage_battery([0x0e, 0xdd, 0x20]).unwrap().percent,
            Some(10)
        );
    }

    #[test]
    fn unified_percent_requires_capability_and_good_status() {
        assert_eq!(unified_battery([0xf, 0, 0], [0, 1, 0]).percent, None);
        assert_eq!(unified_battery([0xf, 2, 0], [0, 1, 0]).percent, Some(0));
        assert_eq!(unified_battery([0xf, 2, 0], [100, 8, 3]).percent, Some(100));
        assert_eq!(unified_battery([0xf, 2, 0], [101, 8, 0]).percent, None);
        assert_eq!(
            unified_battery([0xf, 2, 0], [80, 4, 4]),
            BatteryReading {
                percent: None,
                charging: None,
                estimated: false,
                voltage_mv: None,
            }
        );
    }

    #[test]
    fn stale_events_wrong_target_and_truncated_responses_do_not_match() {
        let error = probe(Target::ReceiverSlot(2), Report::Long, 15, |request| {
            let correct = response(request, [4, 0, 15]);
            for (i, byte) in [(1, 3), (2, 1), (3, 0x10), (6, 14)] {
                let mut wrong = correct.clone();
                wrong[i] = byte;
                assert_eq!(request.classify(&wrong), ReplyMatch::Unmatched);
            }
            assert_eq!(request.classify(&correct[..6]), ReplyMatch::Unmatched);
            let mut err = correct.clone();
            err[2] = 0xff;
            err[3] = request.bytes()[2];
            err[4] = request.bytes()[3];
            err[5] = 8;
            assert_eq!(request.classify(&err), ReplyMatch::Error(8));
            Some(err)
        })
        .unwrap_err();
        assert_eq!(error, ProbeError::Protocol(8));
    }

    #[test]
    fn no_followup_on_timeout_wrong_protocol_or_invalid_target() {
        for target in [
            Target::ReceiverSlot(0),
            Target::ReceiverSlot(7),
            Target::ReceiverSlot(255),
        ] {
            assert_eq!(
                probe(target, Report::Long, 1, |_| panic!("no request")),
                Err(ProbeError::InvalidTarget)
            );
        }
        assert_eq!(
            probe(Target::Direct, Report::Long, 0, |_| panic!("no request")),
            Err(ProbeError::InvalidNonce)
        );
        let mut calls = 0;
        assert_eq!(
            probe(Target::Direct, Report::Long, 1, |_| {
                calls += 1;
                None
            }),
            Err(ProbeError::NoReply)
        );
        assert_eq!(calls, 1);
        assert_eq!(
            probe(Target::Direct, Report::Long, 1, |q| Some(response(
                q,
                [1, 0, 1]
            ))),
            Err(ProbeError::UnsupportedProtocol)
        );
    }
}
