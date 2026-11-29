use std::collections::{BTreeMap, VecDeque};
use std::ops::RangeInclusive;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use minijinja::{Environment, ErrorKind, Template, UndefinedBehavior, Value};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::sandbox_token::hex;
use super::{Handle, SandboxName};
use crate::{Error, Result};

const LABEL_MAX: usize = 63;
const NAME_MAX: usize = 253;
const MAX_TEMPLATES: usize = 8;
const RANDOM_TRIES: usize = 3;
const RANDOM_LENGTHS: RangeInclusive<usize> = 4..=32;
const HASH_LENGTHS: RangeInclusive<usize> = 4..=64;
const NAMES: [&str; 6] = ["user", "sandbox", "port", "domain", "random", "hash"];
const DEFAULTS: [&str; 2] = [
    "{{ user }}.{{ domain }}",
    "{{ random(16) }}-{{ user }}.{{ domain }}",
];
const EXAMPLE_DRAW: &str = "q4m8x2k7w9t3r6z1b5n0c8v2l7h4j9f3";

validated_string!(Hostname, check);

fn check(value: &str) -> Result<()> {
    let labels: Vec<&str> = value.split('.').collect();
    if value.len() <= NAME_MAX && labels.len() >= 2 && labels.iter().all(|label| is_label(label)) {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "hostname {value:?} must be two or more labels of lowercase letters, digits and inner \
             dashes, each at most 63 characters and 253 in all"
        )))
    }
}

fn is_label(label: &str) -> bool {
    (1..=LABEL_MAX).contains(&label.len())
        && label
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
        && !label.starts_with('-')
        && !label.ends_with('-')
}

/// What a hostname template is rendered with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateInput {
    pub user: Handle,
    pub sandbox: SandboxName,
    pub port: u16,
    /// The tunnel's domain, which every rendered name must be under.
    pub domain: String,
}

impl TemplateInput {
    fn context(&self) -> Value {
        context(
            self.user.as_str(),
            self.sandbox.as_str(),
            self.port,
            &self.domain,
        )
    }
}

fn context(user: &str, sandbox: &str, port: u16, domain: &str) -> Value {
    Value::from(BTreeMap::from([
        ("user", Value::from(user)),
        ("sandbox", Value::from(sandbox)),
        ("port", Value::from(port)),
        ("domain", Value::from(domain)),
    ]))
}

/// Jinja templates that each give a whole hostname, tried first to last. They name only `user`,
/// `sandbox`, `port`, `domain`, `random(n)` and `hash(n, ...)`, beside the standard filters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<String>", into = "Vec<String>")]
pub struct HostnameTemplates(Vec<String>);

impl HostnameTemplates {
    /// Refuses a template that names anything else or fails to render.
    pub fn new(templates: Vec<String>) -> Result<Self> {
        counted(&templates)?;
        let draws = Draws::shared();
        let environment = environment(&draws);
        for (index, source) in templates.iter().enumerate() {
            vetted(&environment, &draws, index + 1, source)?;
        }
        Ok(Self(templates))
    }

    #[must_use]
    pub fn as_slice(&self) -> &[String] {
        &self.0
    }

    /// The first name a template gives that is not `taken`. A template that calls `random` is
    /// tried with three draws, another once. Each `random(n)` call takes the first `n`
    /// characters of a `draw`, which gives at least 32 lowercase letters and digits, from a
    /// letter.
    pub fn render(
        &self,
        input: &TemplateInput,
        draw: &mut dyn FnMut() -> String,
        taken: &dyn Fn(&Hostname) -> bool,
    ) -> Result<Hostname> {
        let draws = Draws::shared();
        let environment = environment(&draws);
        let context = input.context();
        let mut tried: Vec<Hostname> = Vec::new();
        for (index, source) in self.0.iter().enumerate() {
            let number = index + 1;
            let template = compiled(&environment, number, source)?;
            let attempts = if template.undeclared_variables(false).contains("random") {
                RANDOM_TRIES
            } else {
                1
            };
            for _ in 0..attempts {
                let text = rendered(&template, number, &context, &draws, draw)?;
                let hostname = under(number, text, &input.domain)?;
                if !taken(&hostname) {
                    return Ok(hostname);
                }
                if !tried.contains(&hostname) {
                    tried.push(hostname);
                }
            }
        }
        let tried: Vec<&str> = tried.iter().map(Hostname::as_str).collect();
        Err(Error::Invalid(format!(
            "no free hostname: tried {}",
            tried.join(", ")
        )))
    }

    /// What each template gives on its own, as `render` gives it with nothing taken and each
    /// `random(n)` the head of one example draw. A template that `new` or `render` refuses
    /// gets the sentence in its place; a list that `new` refuses as a whole is refused.
    pub fn preview(templates: &[String], input: &TemplateInput) -> Result<Vec<HostnamePreview>> {
        counted(templates)?;
        let draws = Draws::shared();
        let environment = environment(&draws);
        let context = input.context();
        let mut draw = || EXAMPLE_DRAW.to_owned();
        templates
            .iter()
            .enumerate()
            .map(|(index, source)| {
                let number = index + 1;
                let given = vetted(&environment, &draws, number, source).and_then(|template| {
                    let text = rendered(&template, number, &context, &draws, &mut draw)?;
                    under(number, text, &input.domain)
                });
                let hostname = match given {
                    Ok(hostname) => Ok(hostname),
                    Err(Error::Invalid(sentence)) => Err(sentence),
                    Err(failure) => return Err(failure),
                };
                Ok(HostnamePreview {
                    template: source.clone(),
                    hostname,
                })
            })
            .collect()
    }
}

impl Default for HostnameTemplates {
    fn default() -> Self {
        Self(DEFAULTS.map(str::to_owned).to_vec())
    }
}

impl TryFrom<Vec<String>> for HostnameTemplates {
    type Error = Error;

    fn try_from(templates: Vec<String>) -> Result<Self> {
        Self::new(templates)
    }
}

impl From<HostnameTemplates> for Vec<String> {
    fn from(templates: HostnameTemplates) -> Self {
        templates.0
    }
}

/// What one template gives on its own, or the sentence that refuses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostnamePreview {
    pub template: String,
    pub hostname: Result<Hostname, String>,
}

/// The draws one render hands `random`, in the order it calls it, and how many it asked for.
#[derive(Default)]
struct Draws {
    drawn: VecDeque<String>,
    wanted: usize,
}

impl Draws {
    fn shared() -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self::default()))
    }
}

fn lock(draws: &Mutex<Draws>) -> MutexGuard<'_, Draws> {
    draws.lock().unwrap_or_else(PoisonError::into_inner)
}

fn environment<'source>(draws: &Arc<Mutex<Draws>>) -> Environment<'source> {
    let mut environment = Environment::new();
    environment.set_undefined_behavior(UndefinedBehavior::Strict);
    let draws = Arc::clone(draws);
    environment.add_function("random", move |length: usize| random(&draws, length));
    environment.add_function("hash", hash);
    environment
}

fn random(draws: &Mutex<Draws>, length: usize) -> Result<String, minijinja::Error> {
    if !RANDOM_LENGTHS.contains(&length) {
        return Err(minijinja::Error::new(
            ErrorKind::InvalidOperation,
            "random(n) takes n from 4 to 32",
        ));
    }
    let mut draws = lock(draws);
    draws.wanted += 1;
    Ok(match draws.drawn.pop_front() {
        Some(next) => next[..length].to_owned(),
        None => "a".repeat(length),
    })
}

fn hash(length: usize, values: &[Value]) -> Result<String, minijinja::Error> {
    if !HASH_LENGTHS.contains(&length) {
        return Err(minijinja::Error::new(
            ErrorKind::InvalidOperation,
            "hash(n, ...) takes n from 4 to 64",
        ));
    }
    let joined: Vec<String> = values.iter().map(ToString::to_string).collect();
    let mut digest = hex(&Sha256::digest(joined.join("\0").as_bytes()));
    digest.truncate(length);
    Ok(digest)
}

fn counted(templates: &[String]) -> Result<()> {
    if templates.is_empty() {
        return Err(Error::Invalid(
            "a hostname template list needs at least one template".to_owned(),
        ));
    }
    if templates.len() > MAX_TEMPLATES {
        return Err(Error::Invalid(format!(
            "a hostname template list holds at most {MAX_TEMPLATES} templates"
        )));
    }
    Ok(())
}

/// Refuses a template that names anything else or fails to render.
fn vetted<'env, 'source>(
    environment: &'env Environment<'source>,
    draws: &Mutex<Draws>,
    number: usize,
    source: &'source str,
) -> Result<Template<'env, 'source>> {
    let template = compiled(environment, number, source)?;
    let mut unknown: Vec<String> = template
        .undeclared_variables(false)
        .into_iter()
        .filter(|name| !NAMES.contains(&name.as_str()))
        .collect();
    unknown.sort();
    if let Some(name) = unknown.first() {
        return Err(Error::Invalid(format!(
            "template {number}: unknown name {name:?}"
        )));
    }
    let sample = context("user", "sandbox", 8080, "example.com");
    let mut sample_draw = || "a".repeat(*RANDOM_LENGTHS.end());
    rendered(&template, number, &sample, draws, &mut sample_draw)?;
    Ok(template)
}

fn compiled<'env, 'source>(
    environment: &'env Environment<'source>,
    number: usize,
    source: &'source str,
) -> Result<Template<'env, 'source>> {
    environment
        .template_from_str(source)
        .map_err(|error| refused(number, &error))
}

/// Renders once to learn how many draws `random` asks for, then again with that many.
fn rendered(
    template: &Template<'_, '_>,
    number: usize,
    context: &Value,
    draws: &Mutex<Draws>,
    draw: &mut dyn FnMut() -> String,
) -> Result<String> {
    *lock(draws) = Draws::default();
    let text = template
        .render(context)
        .map_err(|error| refused(number, &error))?;
    let wanted = lock(draws).wanted;
    if wanted == 0 {
        return Ok(text);
    }
    let queue = (0..wanted)
        .map(|_| checked(draw()))
        .collect::<Result<VecDeque<_>>>()?;
    *lock(draws) = Draws {
        drawn: queue,
        wanted: 0,
    };
    template
        .render(context)
        .map_err(|error| refused(number, &error))
}

fn checked(drawn: String) -> Result<String> {
    let from_letter = drawn.starts_with(|c: char| c.is_ascii_lowercase());
    let letters_and_digits = drawn
        .bytes()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    if drawn.len() >= *RANDOM_LENGTHS.end() && from_letter && letters_and_digits {
        Ok(drawn)
    } else {
        Err(Error::internal(
            "hostname draw",
            "a draw gives at least 32 lowercase letters and digits, from a letter",
        ))
    }
}

/// A draw for [`HostnameTemplates::render`] from the system's randomness: 32 lowercase letters
/// and digits, from a letter. Empty, which `render` refuses, when the system gives none.
#[must_use]
pub fn random_draw() -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    const LETTERS: usize = 26;
    let length = *RANDOM_LENGTHS.end();
    let mut drawn = String::with_capacity(length);
    let mut bytes = [0; 64];
    while drawn.len() < length {
        if getrandom::fill(&mut bytes).is_err() {
            return String::new();
        }
        for byte in bytes {
            let choices = if drawn.is_empty() {
                LETTERS
            } else {
                ALPHABET.len()
            };
            let byte = usize::from(byte);
            if drawn.len() < length && byte < 256 - 256 % choices {
                drawn.push(char::from(ALPHABET[byte % choices]));
            }
        }
    }
    drawn
}

fn refused(number: usize, error: &minijinja::Error) -> Error {
    let kind = error.kind();
    Error::Invalid(match error.detail() {
        Some(detail) => format!("template {number}: {kind}: {detail}"),
        None => format!("template {number}: {kind}"),
    })
}

fn under(number: usize, text: String, domain: &str) -> Result<Hostname> {
    let below = text
        .strip_suffix(domain)
        .and_then(|head| head.strip_suffix('.'))
        .is_some_and(|head| !head.is_empty());
    if !below {
        return Err(Error::Invalid(format!(
            "template {number} gives {text}, which is not under {domain}"
        )));
    }
    match check(&text) {
        Ok(()) => Ok(Hostname(text)),
        Err(_) => Err(Error::Invalid(format!(
            "template {number} gives {text}, which is not a valid hostname"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fmt::Debug;

    use super::{Hostname, HostnamePreview, HostnameTemplates, TemplateInput, random_draw};
    use crate::domain::{Handle, SandboxName};
    use crate::{Error, Result};

    fn invalid<T: Debug>(result: Result<T>) -> String {
        match result {
            Err(Error::Invalid(message)) => message,
            other => panic!("{other:?}"),
        }
    }

    fn owned(list: &[&str]) -> Vec<String> {
        list.iter().map(|text| (*text).to_owned()).collect()
    }

    fn templates(list: &[&str]) -> Result<HostnameTemplates> {
        HostnameTemplates::new(owned(list))
    }

    fn bob() -> TemplateInput {
        TemplateInput {
            user: Handle::parse("bob").unwrap(),
            ..input()
        }
    }

    fn previewed(list: &[&str]) -> Vec<HostnamePreview> {
        HostnameTemplates::preview(&owned(list), &bob()).unwrap()
    }

    fn gives(template: &str, hostname: &str) -> HostnamePreview {
        HostnamePreview {
            template: template.to_owned(),
            hostname: Ok(name(hostname)),
        }
    }

    fn refused(template: &str, sentence: &str) -> HostnamePreview {
        HostnamePreview {
            template: template.to_owned(),
            hostname: Err(sentence.to_owned()),
        }
    }

    fn input() -> TemplateInput {
        TemplateInput {
            user: Handle::parse("adam").unwrap(),
            sandbox: SandboxName::parse("main").unwrap(),
            port: 8080,
            domain: "corral.example".to_owned(),
        }
    }

    fn name(text: &str) -> Hostname {
        Hostname::parse(text).unwrap()
    }

    const DRAW: &str = "k3x9q2m7z4w8r1t6y5u0p3a8s2d7f4g1";

    fn fixed() -> String {
        DRAW.to_owned()
    }

    fn nothing_taken(_: &Hostname) -> bool {
        false
    }

    #[test]
    fn a_hostname_is_two_or_more_lowercase_labels() {
        let label = "a".repeat(63);
        let longest = format!("{0}.{0}.{0}.{1}", label, "b".repeat(61));
        for text in [
            "adam.corral.example",
            "a.b",
            "8080-main.corral.example",
            "x-1.y",
            &format!("{label}.example"),
            &longest,
        ] {
            assert_eq!(Hostname::parse(text).unwrap().as_str(), text);
        }
        assert_eq!(longest.len(), 253);
        for text in [
            "",
            "example",
            "Adam.corral.example",
            "adam_x.corral.example",
            "-adam.corral.example",
            "adam-.corral.example",
            "adam..example",
            ".adam.example",
            "adam.example.",
            "ad am.example",
            "é.example",
            &format!("{}.example", "a".repeat(64)),
            &format!("{longest}a"),
        ] {
            assert_eq!(
                invalid(Hostname::parse(text)),
                format!(
                    "hostname {text:?} must be two or more labels of lowercase letters, digits \
                     and inner dashes, each at most 63 characters and 253 in all"
                ),
            );
        }
    }

    #[test]
    fn templates_refuse_an_unknown_name_at_construction() {
        assert_eq!(
            invalid(templates(&[
                "{{ user }}.{{ domain }}",
                "{{ prot }}.{{ domain }}"
            ])),
            "template 2: unknown name \"prot\""
        );
        assert_eq!(
            invalid(templates(&["{{ range(3) }}.{{ domain }}"])),
            "template 1: unknown name \"range\""
        );
        assert_eq!(
            invalid(templates(&["{{ zeta }}{{ alpha }}.{{ domain }}"])),
            "template 1: unknown name \"alpha\""
        );
        let known = templates(&[
            "{{ user }}-{{ sandbox }}-{{ port }}.{{ domain }}",
            "{{ random(4) }}{{ hash(8, user) }}.{{ domain }}",
            "{% set x = user|upper|lower %}{{ x }}.{{ domain }}",
        ]);
        assert!(known.is_ok(), "{known:?}");
    }

    #[test]
    fn templates_refuse_what_fails_to_render_at_construction() {
        for (list, message) in [
            (
                &["{{ user"][..],
                "template 1: syntax error: unexpected end of input, expected end of variable block",
            ),
            (
                &["{{ user|nofilter }}.{{ domain }}"],
                "template 1: unknown filter: filter nofilter is unknown",
            ),
            (
                &["{{ user }}.{{ domain }}", "{{ user.x }}.{{ domain }}"],
                "template 2: undefined value: `user.x` is undefined",
            ),
            (
                &["{{ random(3) }}.{{ domain }}"],
                "template 1: invalid operation: random(n) takes n from 4 to 32",
            ),
            (
                &["{{ random(33) }}.{{ domain }}"],
                "template 1: invalid operation: random(n) takes n from 4 to 32",
            ),
            (
                &["{{ hash(3, user) }}.{{ domain }}"],
                "template 1: invalid operation: hash(n, ...) takes n from 4 to 64",
            ),
            (
                &["{{ hash(65, user) }}.{{ domain }}"],
                "template 1: invalid operation: hash(n, ...) takes n from 4 to 64",
            ),
            (
                &["{% include 'other' %}"],
                "template 1: syntax error: unknown statement include",
            ),
        ] {
            assert_eq!(invalid(templates(list)), message, "{list:?}");
        }
    }

    #[test]
    fn a_list_holds_one_to_eight_templates() {
        assert_eq!(
            invalid(templates(&[])),
            "a hostname template list needs at least one template"
        );
        let nine = vec!["{{ user }}.{{ domain }}"; 9];
        assert_eq!(
            invalid(templates(&nine)),
            "a hostname template list holds at most 8 templates"
        );
        assert!(templates(&nine[..8]).is_ok());
    }

    #[test]
    fn the_defaults_give_the_user_then_a_random_prefix() {
        let defaults = HostnameTemplates::default();
        assert_eq!(
            defaults.as_slice(),
            [
                "{{ user }}.{{ domain }}",
                "{{ random(16) }}-{{ user }}.{{ domain }}"
            ]
        );
        assert_eq!(
            defaults
                .render(&input(), &mut fixed, &nothing_taken)
                .unwrap(),
            name("adam.corral.example")
        );
        let first_taken = |hostname: &Hostname| hostname.as_str() == "adam.corral.example";
        assert_eq!(
            defaults.render(&input(), &mut fixed, &first_taken).unwrap(),
            name("k3x9q2m7z4w8r1t6-adam.corral.example")
        );
    }

    #[test]
    fn a_random_template_gets_three_draws_then_the_next_one_is_tried() {
        let list = templates(&["{{ random(4) }}.{{ domain }}", "{{ sandbox }}.{{ domain }}"]);
        let given = ["aaaa", "bbbb", "cccc", "dddd"].map(|head| format!("{head}{}", &DRAW[4..]));
        let drawn = Cell::new(0);
        let mut draw = || {
            let next = given[drawn.get()].clone();
            drawn.set(drawn.get() + 1);
            next
        };
        let random_taken = |hostname: &Hostname| hostname.as_str() != "main.corral.example";
        assert_eq!(
            list.unwrap()
                .render(&input(), &mut draw, &random_taken)
                .unwrap(),
            name("main.corral.example")
        );
        assert_eq!(drawn.get(), 3);
    }

    #[test]
    fn each_random_call_draws_on_its_own() {
        let list = templates(&["{{ random(4) }}-{{ random(6) }}.{{ domain }}"]).unwrap();
        let given = [DRAW.to_owned(), format!("zz{}", &DRAW[2..])];
        let drawn = Cell::new(0);
        let mut draw = || {
            let next = given[drawn.get()].clone();
            drawn.set(drawn.get() + 1);
            next
        };
        assert_eq!(
            list.render(&input(), &mut draw, &nothing_taken).unwrap(),
            name("k3x9-zzx9q2.corral.example")
        );
        assert_eq!(drawn.get(), 2);
    }

    #[test]
    fn an_exhausted_list_names_each_tried_name_once() {
        let own = templates(&[
            "{{ sandbox }}.{{ domain }}",
            "{{ port }}-{{ sandbox }}.{{ domain }}",
            "{{ sandbox }}.{{ domain }}",
        ])
        .unwrap();
        assert_eq!(
            invalid(own.render(&input(), &mut fixed, &|_| true)),
            "no free hostname: tried main.corral.example, 8080-main.corral.example"
        );
        let drawn = Cell::new(0);
        let mut draw = || {
            drawn.set(drawn.get() + 1);
            fixed()
        };
        assert_eq!(
            invalid(HostnameTemplates::default().render(&input(), &mut draw, &|_| true)),
            "no free hostname: tried adam.corral.example, k3x9q2m7z4w8r1t6-adam.corral.example"
        );
        assert_eq!(drawn.get(), 3);
    }

    #[test]
    fn hash_is_the_head_of_a_sha_256_of_its_arguments_joined_by_nul() {
        let list = templates(&[
            "{{ hash(8, user, sandbox) }}.{{ domain }}",
            "{% set h = hash(64, user, sandbox) %}{{ h[:32] }}.{{ h[32:] }}.{{ domain }}",
        ])
        .unwrap();
        let first = list.render(&input(), &mut fixed, &nothing_taken).unwrap();
        assert_eq!(first, name("76c405b5.corral.example"));
        assert_eq!(
            list.render(&input(), &mut fixed, &nothing_taken).unwrap(),
            first
        );
        assert_eq!(
            list.render(&input(), &mut fixed, &|hostname| *hostname == first)
                .unwrap(),
            name(
                "76c405b5facc3a9c1a54f21c6fc7e459.a9b83383cd9eb33509f1ddc702bd891d.corral.example"
            )
        );
        let port_only = templates(&["{{ hash(6, port) }}.{{ domain }}"]).unwrap();
        assert_eq!(
            port_only
                .render(&input(), &mut fixed, &nothing_taken)
                .unwrap(),
            name("6c2376.corral.example")
        );
    }

    #[test]
    fn a_rendered_name_must_be_a_hostname_under_the_domain() {
        for (list, message) in [
            (
                &["{{ sandbox }}.other.example"][..],
                "template 1 gives main.other.example, which is not under corral.example",
            ),
            (
                &["{{ domain }}"],
                "template 1 gives corral.example, which is not under corral.example",
            ),
            (
                &["{{ user }}.{{ domain }}", "{{ sandbox }}x{{ domain }}"],
                "template 2 gives mainxcorral.example, which is not under corral.example",
            ),
            (
                &["{{ sandbox }}_x.{{ domain }}"],
                "template 1 gives main_x.corral.example, which is not a valid hostname",
            ),
            (
                &["{{ user|upper }}.{{ domain }}"],
                "template 1 gives ADAM.corral.example, which is not a valid hostname",
            ),
        ] {
            let taken_first = |hostname: &Hostname| hostname.as_str() == "adam.corral.example";
            assert_eq!(
                invalid(
                    templates(list)
                        .unwrap()
                        .render(&input(), &mut fixed, &taken_first)
                ),
                message,
                "{list:?}"
            );
        }
    }

    #[test]
    fn a_draw_that_is_not_letters_and_digits_from_a_letter_is_an_internal_error() {
        let defaults = HostnameTemplates::default();
        for bad in [
            "",
            "abc",
            "1bcdefghijklmnop",
            "Abcdefghijklmnop",
            "abcdefgh-jklmnop",
        ] {
            let mut draw = || bad.to_owned();
            assert!(
                matches!(
                    defaults.render(&input(), &mut draw, &|hostname| hostname.as_str()
                        == "adam.corral.example"),
                    Err(Error::Internal { .. })
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_random_draw_is_what_render_takes_and_differs_each_time() {
        let drawn = random_draw();
        assert_eq!(drawn.len(), 32, "{drawn}");
        assert!(
            drawn.starts_with(|c: char| c.is_ascii_lowercase()),
            "{drawn}"
        );
        assert!(
            drawn
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit()),
            "{drawn}"
        );
        assert_ne!(random_draw(), drawn);
        let mut draw = random_draw;
        let named = HostnameTemplates::default()
            .render(&input(), &mut draw, &|hostname| {
                hostname.as_str() == "adam.corral.example"
            })
            .unwrap();
        assert!(named.as_str().ends_with("-adam.corral.example"), "{named}");
    }

    #[test]
    fn a_preview_gives_each_template_alone_with_an_example_draw_and_nothing_taken() {
        let defaults = HostnameTemplates::default();
        assert_eq!(
            HostnameTemplates::preview(defaults.as_slice(), &bob()).unwrap(),
            [
                gives("{{ user }}.{{ domain }}", "bob.corral.example"),
                gives(
                    "{{ random(16) }}-{{ user }}.{{ domain }}",
                    "q4m8x2k7w9t3r6z1-bob.corral.example"
                ),
            ]
        );
        let same = "{{ sandbox }}-{{ port }}.{{ domain }}";
        assert_eq!(
            previewed(&[same, same]),
            [
                gives(same, "main-8080.corral.example"),
                gives(same, "main-8080.corral.example")
            ]
        );
    }

    #[test]
    fn a_preview_hashes_for_real() {
        let template = "{{ hash(8, user, sandbox) }}.{{ domain }}";
        assert_eq!(
            previewed(&[template]),
            [gives(template, "012d8ca4.corral.example")]
        );
    }

    #[test]
    fn a_preview_gives_a_refused_template_its_sentence_and_still_renders_the_others() {
        let list = [
            "{{ user }}.{{ domain }}",
            "{{ prot }}.{{ domain }}",
            "{{ random(3) }}.{{ domain }}",
            "{{ sandbox }}.other.example",
            "{{ user",
            "{{ sandbox }}.{{ domain }}",
        ];
        assert_eq!(
            previewed(&list),
            [
                gives(list[0], "bob.corral.example"),
                refused(list[1], "template 2: unknown name \"prot\""),
                refused(
                    list[2],
                    "template 3: invalid operation: random(n) takes n from 4 to 32"
                ),
                refused(
                    list[3],
                    "template 4 gives main.other.example, which is not under corral.example"
                ),
                refused(
                    list[4],
                    "template 5: syntax error: unexpected end of input, expected end of variable \
                     block"
                ),
                gives(list[5], "main.corral.example"),
            ]
        );
    }

    #[test]
    fn a_preview_refuses_a_list_no_list_holds() {
        let nine = vec!["{{ user }}.{{ domain }}".to_owned(); 9];
        assert_eq!(
            invalid(HostnameTemplates::preview(&nine, &bob())),
            "a hostname template list holds at most 8 templates"
        );
        assert_eq!(
            invalid(HostnameTemplates::preview(&[], &bob())),
            "a hostname template list needs at least one template"
        );
        assert_eq!(
            HostnameTemplates::preview(&nine[..8], &bob())
                .unwrap()
                .len(),
            8
        );
    }

    #[test]
    fn templates_read_from_json_through_their_rules() {
        let read: HostnameTemplates =
            serde_json::from_str(r#"["{{ sandbox }}.{{ domain }}"]"#).unwrap();
        assert_eq!(read.as_slice(), ["{{ sandbox }}.{{ domain }}"]);
        assert_eq!(
            serde_json::to_string(&read).unwrap(),
            r#"["{{ sandbox }}.{{ domain }}"]"#
        );
        let refused = serde_json::from_str::<HostnameTemplates>(r#"["{{ prot }}"]"#).unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("template 1: unknown name \"prot\""),
            "{refused}"
        );
    }
}
