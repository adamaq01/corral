use std::ops::RangeInclusive;

use crate::{Error, Result};

const LENGTHS: RangeInclusive<usize> = 1..=128;

validated_string!(GroupName, check);

fn check(value: &str) -> Result<()> {
    if LENGTHS.contains(&value.chars().count())
        && !value.chars().any(char::is_control)
        && value.trim() == value
    {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "group {value:?} must be 1 to 128 characters, without control characters or spaces at \
             either end"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::GroupName;
    use crate::Error;

    #[test]
    fn a_group_name_is_its_claim_s_text_up_to_128_characters() {
        for good in [
            "family",
            "/corral/family",
            "Corral Admins",
            "é",
            &"g".repeat(128),
        ] {
            assert_eq!(GroupName::parse(good).unwrap().as_str(), good);
        }
        for bad in ["", " family", "family ", "fam\nily", &"g".repeat(129)] {
            assert!(
                matches!(GroupName::parse(bad), Err(Error::Invalid(_))),
                "{bad:?}"
            );
        }
        assert_eq!(
            GroupName::parse("").unwrap_err().to_string(),
            "invalid: group \"\" must be 1 to 128 characters, without control characters or \
             spaces at either end"
        );
    }
}
