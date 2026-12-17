//! 离线节点地理位置启发式解析。
//!
//! 本功能不支持外部第三方探针服务端，也不擅自把用户私密主机 IP 发给第三方在线
//! GeoIP 接口。对未手动填写地理覆盖的主机，按主机名 / 分组 / 标签里的常见机房
//! 与城市代号做纯本地离线匹配，并在世界点阵图上给出确定性的坐标；用户随时可以在
//! 节点详情抽屉中手动覆盖国家代码、城市与坐标。

use winssh_domain::{
    host::Host,
    probe::{ProbeGeo, ProbeRegion},
};

struct GeoPreset {
    keywords: &'static [&'static str],
    cc: &'static str,
    city: &'static str,
    region: ProbeRegion,
    lat: f32,
    lon: f32,
}

/// 常见全球机房与城市预设表。顺序靠前的精确关键词优先命中。
const PRESETS: &[GeoPreset] = &[
    GeoPreset {
        keywords: &["hongkong", "hong-kong", "hk-", "-hk", ".hk", "香港"],
        cc: "HK",
        city: "香港",
        region: ProbeRegion::Apac,
        lat: 22.3,
        lon: 114.2,
    },
    GeoPreset {
        keywords: &["tokyo", "tyo", "nrt", "jp-tyo", "东京", "日本"],
        cc: "JP",
        city: "东京",
        region: ProbeRegion::Apac,
        lat: 35.7,
        lon: 139.7,
    },
    GeoPreset {
        keywords: &["osaka", "kix", "大阪"],
        cc: "JP",
        city: "大阪",
        region: ProbeRegion::Apac,
        lat: 34.7,
        lon: 135.5,
    },
    GeoPreset {
        keywords: &["singapore", "sgp", "sin-", "sg-", "-sg", "新加坡"],
        cc: "SG",
        city: "新加坡",
        region: ProbeRegion::Apac,
        lat: 1.3,
        lon: 103.8,
    },
    GeoPreset {
        keywords: &["seoul", "icn", "kr-", "-kr", "首尔", "韩国"],
        cc: "KR",
        city: "首尔",
        region: ProbeRegion::Apac,
        lat: 37.6,
        lon: 127.0,
    },
    GeoPreset {
        keywords: &["taipei", "tpe", "tw-", "-tw", "台北", "台湾"],
        cc: "TW",
        city: "台北",
        region: ProbeRegion::Apac,
        lat: 25.0,
        lon: 121.5,
    },
    GeoPreset {
        keywords: &["sydney", "syd", "au-", "-au", "悉尼", "澳洲"],
        cc: "AU",
        city: "悉尼",
        region: ProbeRegion::Apac,
        lat: -33.9,
        lon: 151.2,
    },
    GeoPreset {
        keywords: &["shanghai", "sh-", "-sh", "上海"],
        cc: "CN",
        city: "上海",
        region: ProbeRegion::Cn,
        lat: 31.2,
        lon: 121.5,
    },
    GeoPreset {
        keywords: &["beijing", "bj-", "-bj", "北京"],
        cc: "CN",
        city: "北京",
        region: ProbeRegion::Cn,
        lat: 39.9,
        lon: 116.4,
    },
    GeoPreset {
        keywords: &["shenzhen", "sz-", "-sz", "深圳"],
        cc: "CN",
        city: "深圳",
        region: ProbeRegion::Cn,
        lat: 22.5,
        lon: 114.1,
    },
    GeoPreset {
        keywords: &["hangzhou", "hz-", "-hz", "杭州"],
        cc: "CN",
        city: "杭州",
        region: ProbeRegion::Cn,
        lat: 30.3,
        lon: 120.2,
    },
    GeoPreset {
        keywords: &["guangzhou", "gz-", "-gz", "广州"],
        cc: "CN",
        city: "广州",
        region: ProbeRegion::Cn,
        lat: 23.1,
        lon: 113.3,
    },
    GeoPreset {
        keywords: &["chengdu", "cd-", "成都"],
        cc: "CN",
        city: "成都",
        region: ProbeRegion::Cn,
        lat: 30.6,
        lon: 104.1,
    },
    GeoPreset {
        keywords: &["frankfurt", "fra", "de-", "-de", "法兰克福", "德国"],
        cc: "DE",
        city: "法兰克福",
        region: ProbeRegion::Eu,
        lat: 50.1,
        lon: 8.7,
    },
    GeoPreset {
        keywords: &["london", "lon", "lhr", "gb-", "uk-", "伦敦", "英国"],
        cc: "GB",
        city: "伦敦",
        region: ProbeRegion::Eu,
        lat: 51.5,
        lon: -0.1,
    },
    GeoPreset {
        keywords: &["amsterdam", "ams", "nl-", "-nl", "阿姆斯特丹", "荷兰"],
        cc: "NL",
        city: "阿姆斯特丹",
        region: ProbeRegion::Eu,
        lat: 52.4,
        lon: 4.9,
    },
    GeoPreset {
        keywords: &["paris", "cdg", "fr-", "-fr", "巴黎", "法国"],
        cc: "FR",
        city: "巴黎",
        region: ProbeRegion::Eu,
        lat: 48.9,
        lon: 2.3,
    },
    GeoPreset {
        keywords: &["sanjose", "san-jose", "sjc", "圣何塞"],
        cc: "US",
        city: "圣何塞",
        region: ProbeRegion::Na,
        lat: 37.3,
        lon: -121.9,
    },
    GeoPreset {
        keywords: &["losangeles", "los-angeles", "lax", "洛杉矶"],
        cc: "US",
        city: "洛杉矶",
        region: ProbeRegion::Na,
        lat: 34.0,
        lon: -118.2,
    },
    GeoPreset {
        keywords: &["seattle", "sea-", "西雅图"],
        cc: "US",
        city: "西雅图",
        region: ProbeRegion::Na,
        lat: 47.6,
        lon: -122.3,
    },
    GeoPreset {
        keywords: &["newyork", "new-york", "nyc", "ewr", "纽约"],
        cc: "US",
        city: "纽约",
        region: ProbeRegion::Na,
        lat: 40.7,
        lon: -74.0,
    },
    GeoPreset {
        keywords: &["dallas", "dfw", "达拉斯"],
        cc: "US",
        city: "达拉斯",
        region: ProbeRegion::Na,
        lat: 32.8,
        lon: -96.8,
    },
    GeoPreset {
        keywords: &["chicago", "ord", "芝加哥"],
        cc: "US",
        city: "芝加哥",
        region: ProbeRegion::Na,
        lat: 41.9,
        lon: -87.6,
    },
    GeoPreset {
        keywords: &["silicon", "us-west", "美西"],
        cc: "US",
        city: "美西",
        region: ProbeRegion::Na,
        lat: 37.4,
        lon: -122.1,
    },
    GeoPreset {
        keywords: &["us-east", "virginia", "美东"],
        cc: "US",
        city: "美东",
        region: ProbeRegion::Na,
        lat: 39.0,
        lon: -77.5,
    },
    GeoPreset {
        keywords: &["jp-", "-jp", ".jp"],
        cc: "JP",
        city: "日本",
        region: ProbeRegion::Apac,
        lat: 35.7,
        lon: 139.7,
    },
    GeoPreset {
        keywords: &["us-", "-us", "美国"],
        cc: "US",
        city: "美国",
        region: ProbeRegion::Na,
        lat: 37.3,
        lon: -121.9,
    },
    GeoPreset {
        keywords: &["cn-", "-cn", "aliyun", "tencent", "国内", "境内"],
        cc: "CN",
        city: "中国大陆",
        region: ProbeRegion::Cn,
        lat: 31.2,
        lon: 121.5,
    },
];

/// 可供用户在编辑地理覆盖时快速选取的常用机房列表。
pub fn preset_cities() -> Vec<ProbeGeo> {
    PRESETS
        .iter()
        .take(22)
        .map(|p| ProbeGeo {
            country_code: p.cc.into(),
            city: p.city.into(),
            region: p.region,
            lat: p.lat,
            lon: p.lon,
            isp: "".into(),
        })
        .collect()
}

/// 离线推断主机地理位置。优先匹配主机名、主机地址、分组名与标签。
/// 若完全无地理线索，私有/内网 IP 落在本地观测区（CN），其余按稳定散列落位避免重叠。
pub fn infer_geo(host: &Host, group_name: &str, auto_geo: bool) -> ProbeGeo {
    if !auto_geo {
        return fallback_geo(host);
    }

    let mut haystack = String::with_capacity(128);
    haystack.push_str(&host.name.to_lowercase());
    haystack.push(' ');
    haystack.push_str(&host.hostname.to_lowercase());
    haystack.push(' ');
    haystack.push_str(&group_name.to_lowercase());
    for tag in &host.tags {
        haystack.push(' ');
        haystack.push_str(&tag.to_lowercase());
    }

    for preset in PRESETS {
        if preset.keywords.iter().any(|kw| haystack.contains(kw)) {
            return ProbeGeo {
                country_code: preset.cc.into(),
                city: preset.city.into(),
                region: preset.region,
                lat: preset.lat,
                lon: preset.lon,
                isp: infer_isp(&haystack).into(),
            };
        }
    }

    fallback_geo(host)
}

fn infer_isp(haystack: &str) -> &'static str {
    if haystack.contains("aws") || haystack.contains("ec2") {
        "AWS"
    } else if haystack.contains("aliyun") || haystack.contains("ecs") || haystack.contains("阿里") {
        "阿里云"
    } else if haystack.contains("tencent") || haystack.contains("cvm") || haystack.contains("腾讯") {
        "腾讯云"
    } else if haystack.contains("vultr") {
        "Vultr"
    } else if haystack.contains("hetzner") {
        "Hetzner"
    } else if haystack.contains("linode") || haystack.contains("akamai") {
        "Linode"
    } else if haystack.contains("digitalocean") || haystack.contains("do-") {
        "DigitalOcean"
    } else if haystack.contains("oracle") || haystack.contains("oci") {
        "Oracle Cloud"
    } else if haystack.contains("dmit") {
        "DMIT"
    } else if haystack.contains("bwg") || haystack.contains("bandwagon") {
        "BandwagonHOST"
    } else if haystack.contains("cloudflare") {
        "Cloudflare"
    } else {
        ""
    }
}

fn fallback_geo(host: &Host) -> ProbeGeo {
    if is_private_addr(&host.hostname) {
        return ProbeGeo {
            country_code: "LAN".into(),
            city: "内网".into(),
            region: ProbeRegion::Cn,
            lat: 31.2,
            lon: 121.5,
            isp: "Private".into(),
        };
    }
    // 没命中关键词时按 host id 落在东亚默认区域，微小偏移防重叠。
    let hash = host
        .id
        .bytes()
        .fold(0u32, |acc, b| acc.wrapping_mul(31).wrapping_add(u32::from(b)));
    let lat_offset = ((hash % 7) as f32 - 3.) * 1.1;
    let lon_offset = (((hash / 7) % 9) as f32 - 4.) * 1.3;
    ProbeGeo {
        country_code: "--".into(),
        city: "".into(),
        region: ProbeRegion::Other,
        lat: (30.0 + lat_offset).clamp(-50.0, 68.0),
        lon: (116.0 + lon_offset).clamp(-165.0, 165.0),
        isp: "".into(),
    }
}

fn is_private_addr(hostname: &str) -> bool {
    let trimmed = hostname.trim();
    if trimmed == "localhost" || trimmed.ends_with(".local") || trimmed.ends_with(".internal") {
        return true;
    }
    let Ok(ip) = trimmed.parse::<std::net::IpAddr>() else {
        return false;
    };
    match ip {
        std::net::IpAddr::V4(v4) => {
            v4.is_private() || v4.is_loopback() || v4.is_link_local()
        }
        std::net::IpAddr::V6(v6) => v6.is_loopback(),
    }
}

#[cfg(test)]
#[path = "tests/geo.rs"]
mod tests;
