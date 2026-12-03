#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    Restore,
    AlreadyRestored,
    PreserveCurrent,
}

pub fn recovery(current: u128, original: u128, applied: u128) -> Recovery {
    if current == original {
        Recovery::AlreadyRestored
    } else if current == applied {
        Recovery::Restore
    } else {
        Recovery::PreserveCurrent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_only_the_scheme_set_by_the_trial() {
        assert!(matches!(recovery(20, 10, 20), Recovery::Restore));
        assert!(matches!(recovery(10, 10, 20), Recovery::AlreadyRestored));
        assert!(matches!(recovery(30, 10, 20), Recovery::PreserveCurrent));
    }
}
