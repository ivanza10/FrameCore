pub fn version(text: &str) -> Option<[u32; 3]> {
    let mut parts = text.split('.');
    let parsed = [
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ];
    let [major, minor, patch] = parsed;
    (parts.next().is_none() && text == format!("{major}.{minor}.{patch}")).then_some(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_releases_numerically_and_rejects_noncanonical_versions() {
        assert!(version("0.6.10") > version("0.6.9"));
        assert!(version("1.0.0") > version("0.99.99"));
        for invalid in ["", "v1.0.0", "1.0.0-rc.1", "../x", "01.0.0", "1.0.+0"] {
            assert_eq!(version(invalid), None);
        }
    }
}
