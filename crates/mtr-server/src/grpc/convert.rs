//! Conversions between database/REST representations and the wire protocol.

use mtr_proto::v1 as pb;

use crate::db::targets::TargetRow;

/// Wire value of a protocol name stored in the database.
pub fn protocol_to_proto(name: &str) -> pb::Protocol {
    match name {
        "icmp" => pb::Protocol::Icmp,
        "udp" => pb::Protocol::Udp,
        "tcp" => pb::Protocol::Tcp,
        _ => pb::Protocol::Unspecified,
    }
}

/// Wire value of a multipath strategy name.
pub fn multipath_to_proto(name: &str) -> pb::MultipathStrategy {
    match name {
        "classic" => pb::MultipathStrategy::Classic,
        "dublin" => pb::MultipathStrategy::Dublin,
        // `paris` and anything unknown: the agent treats UNSPECIFIED as paris.
        _ => pb::MultipathStrategy::Paris,
    }
}

/// Wire value of an address family name.
pub fn family_to_proto(name: &str) -> pb::AddressFamily {
    match name {
        "ipv4" => pb::AddressFamily::Ipv4,
        "ipv6" => pb::AddressFamily::Ipv6,
        _ => pb::AddressFamily::Unspecified,
    }
}

/// A stored target as the agent sees it. A missing port becomes `0`
/// (protocol default).
pub fn target_to_proto(t: &TargetRow) -> pb::Target {
    pb::Target {
        id: t.id.to_string(),
        host: t.host.clone(),
        protocol: protocol_to_proto(&t.protocol).into(),
        port: t.port.and_then(|p| u32::try_from(p).ok()).unwrap_or(0),
        interval_s: u32::try_from(t.interval_s).unwrap_or(0),
        rounds: u32::try_from(t.rounds).unwrap_or(0),
        max_ttl: u32::try_from(t.max_ttl).unwrap_or(0),
        multipath: multipath_to_proto(&t.multipath).into(),
        address_family: family_to_proto(&t.address_family).into(),
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use uuid::Uuid;

    use super::*;

    fn row() -> TargetRow {
        TargetRow {
            id: Uuid::new_v4(),
            name: "n".into(),
            host: "example.com".into(),
            protocol: "tcp".into(),
            port: Some(443),
            interval_s: 60,
            rounds: 10,
            max_ttl: 30,
            multipath: "dublin".into(),
            address_family: "ipv6".into(),
            all_agents: true,
            enabled: true,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            agent_ids: vec![],
        }
    }

    #[test]
    fn target_maps_all_fields() {
        let r = row();
        let p = target_to_proto(&r);
        assert_eq!(p.id, r.id.to_string());
        assert_eq!(p.protocol, pb::Protocol::Tcp as i32);
        assert_eq!(p.port, 443);
        assert_eq!(p.multipath, pb::MultipathStrategy::Dublin as i32);
        assert_eq!(p.address_family, pb::AddressFamily::Ipv6 as i32);
        assert_eq!((p.interval_s, p.rounds, p.max_ttl), (60, 10, 30));
    }

    #[test]
    fn missing_port_and_any_family_use_defaults() {
        let mut r = row();
        r.port = None;
        r.protocol = "icmp".into();
        r.address_family = "any".into();
        r.multipath = "paris".into();
        let p = target_to_proto(&r);
        assert_eq!(p.port, 0);
        assert_eq!(p.protocol, pb::Protocol::Icmp as i32);
        assert_eq!(p.address_family, pb::AddressFamily::Unspecified as i32);
        assert_eq!(p.multipath, pb::MultipathStrategy::Paris as i32);
    }
}
