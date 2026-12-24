//! Property tests (Phase 9): notification route patterns.

use mb_core::events::EventPattern;
use proptest::prelude::*;

proptest! {
    #[test]
    fn any_text_is_parsed_or_refused_without_panic(s in ".{0,64}") {
        let _ = EventPattern::parse(&s);
    }

    #[test]
    fn families_match_their_members(family in "[a-z_]{1,12}", member in "[a-z_]{1,12}", other in "[a-z_]{1,12}") {
        let p = EventPattern::parse(&[family.as_str(), ".*"].concat()).unwrap();
        let mine = [family.as_str(), ".", member.as_str()].concat();
        let theirs = [other.as_str(), ".", member.as_str()].concat();
        let all = EventPattern::parse("*").unwrap();
        prop_assert!(p.matches(&mine));
        if other != family {
            prop_assert!(!p.matches(&theirs));
        }
        prop_assert!(all.matches(&theirs));
    }
}
