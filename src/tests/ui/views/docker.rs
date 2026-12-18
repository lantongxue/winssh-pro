use super::*;

#[test]
fn human_size_scales_units() {
    assert_eq!(human_size(512), "512 B");
    assert_eq!(human_size(1024), "1.0 KB");
    assert_eq!(human_size(1536), "1.5 KB");
    assert_eq!(human_size(1024 * 1024), "1.0 MB");
    assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.0 GB");
}

#[test]
fn compact_uptime_parses_docker_status_strings() {
    assert_eq!(compact_uptime_from_status("Up 3 days"), Some("3d".into()));
    assert_eq!(
        compact_uptime_from_status("Up 3 days (healthy)"),
        Some("3d".into())
    );
    assert_eq!(compact_uptime_from_status("Up 5 hours"), Some("5h".into()));
    assert_eq!(
        compact_uptime_from_status("Up About an hour"),
        Some("1h".into())
    );
    assert_eq!(
        compact_uptime_from_status("Up About a minute"),
        Some("1m".into())
    );
    assert_eq!(
        compact_uptime_from_status("Up Less than a second"),
        Some("<1m".into())
    );
    assert_eq!(compact_uptime_from_status("Up 2 weeks"), Some("2w".into()));
    assert_eq!(
        compact_uptime_from_status("Up 3 months"),
        Some("3mo".into())
    );
    assert_eq!(compact_uptime_from_status("Exited (0) 2 days ago"), None);
}

#[test]
fn format_port_chip_deduplicates_ipv4_and_ipv6_mappings() {
    // Docker 经常同时上报 0.0.0.0 和 :: 两条相同端口映射，列表胶囊只显示一份。
    let ports = vec![
        PortMapping {
            host_ip: "0.0.0.0".into(),
            host_port: 8080,
            container_port: 80,
            protocol: "tcp".into(),
        },
        PortMapping {
            host_ip: "::".into(),
            host_port: 8080,
            container_port: 80,
            protocol: "tcp".into(),
        },
        PortMapping {
            host_ip: "".into(),
            host_port: 0,
            container_port: 443,
            protocol: "tcp".into(),
        },
    ];
    assert_eq!(format_port_chip(&ports), Some(":8080→80".into()));

    let multi = vec![
        ports[0].clone(),
        PortMapping {
            host_ip: "0.0.0.0".into(),
            host_port: 8443,
            container_port: 443,
            protocol: "tcp".into(),
        },
    ];
    assert_eq!(format_port_chip(&multi), Some(":8080→80 +1".into()));
    assert_eq!(format_port_chip(&ports[2..]), None);
}

#[test]
fn split_image_tag_preserves_registry_port() {
    let make = |tags: Vec<&str>, dangling: bool| ImageSummary {
        id: "abc123456789".into(),
        full_id: "sha256:abc123456789".into(),
        tags: tags.into_iter().map(SharedString::from).collect(),
        size: 1024,
        created: 0,
        dangling,
        containers: 0,
    };

    let (repo, tag) = split_image_tag(&make(vec!["nginx:1.27-alpine"], false));
    assert_eq!(repo.as_ref(), "nginx");
    assert_eq!(tag.as_ref(), "1.27-alpine");

    // 私有仓库地址带端口时，只切最后一个 `/` 后面的 `:`。
    let (repo, tag) = split_image_tag(&make(vec!["localhost:5000/acme/api:v2"], false));
    assert_eq!(repo.as_ref(), "localhost:5000/acme/api");
    assert_eq!(tag.as_ref(), "v2");

    let (repo, tag) = split_image_tag(&make(vec!["localhost:5000/acme/api"], false));
    assert_eq!(repo.as_ref(), "localhost:5000/acme/api");
    assert_eq!(tag.as_ref(), "latest");

    let (repo, _) = split_image_tag(&make(vec![], true));
    assert_eq!(repo.as_ref(), "<none>");
}
