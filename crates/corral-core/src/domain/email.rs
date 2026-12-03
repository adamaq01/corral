use crate::{Error, Result};

const MAX_LEN: usize = 254;

validated_string!(Email, check);

fn check(value: &str) -> Result<()> {
    let readable =
        value.len() <= MAX_LEN && !value.chars().any(|c| c.is_whitespace() || c.is_control());
    match value.split_once('@') {
        Some((name, domain))
            if readable && !name.is_empty() && !domain.is_empty() && !domain.contains('@') =>
        {
            Ok(())
        }
        _ => Err(Error::Invalid(format!(
            "email address {value:?} must be a name, one @ and a domain, without spaces, at most \
             254 characters"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::Email;
    use crate::Error;

    #[test]
    fn an_email_address_is_a_name_one_at_and_a_domain() {
        for good in [
            "adam@example.com",
            "Adam.Thibert+corral@mail.example.co.uk",
            "adam@localhost",
            &format!("{}@example.com", "a".repeat(242)),
        ] {
            assert_eq!(Email::parse(good).unwrap().as_str(), good);
        }
        for bad in [
            "",
            "adam",
            "@example.com",
            "adam@",
            "adam@@example.com",
            "adam@example@com",
            "adam @example.com",
            "adam@example.com ",
            "adam@exam\tple.com",
            &format!("{}@example.com", "a".repeat(243)),
        ] {
            assert!(
                matches!(Email::parse(bad), Err(Error::Invalid(_))),
                "{bad:?}"
            );
        }
        assert_eq!(
            Email::parse("adam").unwrap_err().to_string(),
            "invalid: email address \"adam\" must be a name, one @ and a domain, without spaces, \
             at most 254 characters"
        );
    }
}
