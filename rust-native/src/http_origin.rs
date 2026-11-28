use core::net::Ipv4Addr;

pub(crate) fn accepts_form(origin: Option<&str>, host: Option<&str>, ip: Ipv4Addr) -> bool {
    let Some(origin) = origin else {
        return true;
    };
    let Some(authority) = origin.strip_prefix("http://").and_then(http_authority) else {
        return false;
    };
    if let Some(host) = host {
        if !http_authority(host).is_some_and(|host| host.eq_ignore_ascii_case(authority)) {
            return false;
        }
    } else if authority.parse::<Ipv4Addr>() != Ok(ip) {
        return false;
    }
    match authority.parse::<Ipv4Addr>() {
        Ok(address) => address == ip,
        Err(_) => is_local_hostname(authority),
    }
}

fn http_authority(value: &str) -> Option<&str> {
    let host = value.strip_suffix(":80").unwrap_or(value);
    if host.len() > 253
        || !host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return None;
    }
    Some(host)
}

fn is_local_hostname(host: &str) -> bool {
    // Allow local aliases without allowing arbitrary public sites to POST through DNS.
    let mut labels = host.rsplit('.');
    match (labels.next(), labels.next()) {
        (Some(label), None) => label.bytes().any(|byte| byte.is_ascii_alphabetic()),
        (Some(tld), Some(_))
            if tld.eq_ignore_ascii_case("local")
                || tld.eq_ignore_ascii_case("lan")
                || tld.eq_ignore_ascii_case("test") =>
        {
            true
        }
        (Some(arpa), Some(home)) => {
            arpa.eq_ignore_ascii_case("arpa")
                && home.eq_ignore_ascii_case("home")
                && labels.next().is_some()
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 51);

    #[test]
    fn accepts_forms_from_the_controller_ip_and_local_names() {
        for host in [
            "192.0.2.51",
            "backlight",
            "backlight.local",
            "backlight.lan",
            "backlight.test",
            "tv.home.arpa",
        ] {
            assert!(accepts_form(
                Some(&format!("http://{host}")),
                Some(host),
                IP
            ));
        }
        assert!(accepts_form(
            Some("http://backlight.local"),
            Some("Backlight.local:80"),
            IP
        ));
        assert!(accepts_form(None, Some("192.0.2.51"), IP));
    }

    #[test]
    fn rejects_cross_origin_and_public_site_authorities() {
        for (origin, host) in [
            ("http://other.local", "backlight.local"),
            ("http://192.0.2.51", "other.local"),
            ("http://192.0.2.52", "192.0.2.52"),
            ("http://device.example.com", "device.example.com"),
            ("https://backlight.local", "backlight.local"),
            ("http://backlight.local:8080", "backlight.local:8080"),
            ("http://backlight.local/", "backlight.local"),
        ] {
            assert!(
                !accepts_form(Some(origin), Some(host), IP),
                "{origin} {host}"
            );
        }
    }
}
