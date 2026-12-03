//! What `corral-init` and `corral connector` say in their container's log, on standard error: a
//! line each, after the name of the process, with the user and any password taken out of each URL
//! in it. `corral first-start` and `corral agents-apply` speak as `corral-init`, whose steps they
//! are.

use std::io::Write;

pub fn write(out: &mut impl Write, process: &str, text: &str) {
    let _ = writeln!(out, "{process}: {}", without_userinfo(text));
}

pub fn init(text: &str) {
    write(&mut std::io::stderr(), "corral-init", text);
}

/// `text` with the user, and any password, taken out of each URL in it, and the login out of each
/// `user:password@host:path` address, keeping the user of `user@host:path`.
pub fn without_userinfo(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| c == '\'' || c == '"' || c.is_whitespace())
            .unwrap_or(rest.len());
        let (word, tail) = rest.split_at(end);
        shown.push_str(&word_without_userinfo(word));
        let delimiter = tail.chars().next().map_or(0, char::len_utf8);
        shown.push_str(&tail[..delimiter]);
        rest = &tail[delimiter..];
    }
    shown
}

fn word_without_userinfo(word: &str) -> String {
    if let Some((scheme, after)) = word.split_once("://") {
        let (authority, path) = after.split_at(after.find('/').unwrap_or(after.len()));
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        return format!("{scheme}://{host}{path}");
    }
    let head = word.split('/').next().unwrap_or_default();
    match head.rsplit_once('@') {
        Some((login, host)) if login.contains(':') && host.contains(':') => {
            word[login.len() + 1..].to_owned()
        }
        _ => word.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::write;

    #[test]
    fn a_line_is_named_after_its_process_and_shows_no_login() {
        let mut out = Vec::new();
        write(
            &mut out,
            "corral connector",
            "asking Corral at https://me:s3cret@corral.example/api fails",
        );
        write(
            &mut out,
            "corral-init",
            "clones me:s3cret@github.com:me/x.git into ~/x",
        );
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "corral connector: asking Corral at https://corral.example/api fails\n\
             corral-init: clones github.com:me/x.git into ~/x\n"
        );
    }
}
