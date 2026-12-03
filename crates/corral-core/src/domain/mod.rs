macro_rules! validated_string {
    ($name:ident, $check:path) => {
        validated_string!($name, $check, normalize = std::convert::identity);
    };
    ($name:ident, $check:path, normalize = $normalize:path) => {
        #[derive(
            Clone,
            Debug,
            PartialEq,
            Eq,
            Hash,
            PartialOrd,
            Ord,
            serde::Serialize,
            serde::Deserialize,
            ts_rs::TS,
        )]
        #[serde(try_from = "String", into = "String")]
        #[ts(type = "string")]
        pub struct $name(String);

        impl $name {
            pub fn parse(value: &str) -> crate::Result<Self> {
                Self::try_from(value.to_owned())
            }

            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl TryFrom<String> for $name {
            type Error = crate::Error;

            fn try_from(value: String) -> crate::Result<Self> {
                let value = $normalize(value);
                $check(&value)?;
                Ok(Self(value))
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }
    };
}

mod catalog_key;
mod email;
mod entry;
mod exposure;
mod group_name;
mod handle;
mod home_file;
mod hostname;
mod image_reference;
mod picture_url;
mod quantity;
mod reach;
mod repository;
mod resources;
mod sandbox;
mod sandbox_defaults;
mod sandbox_name;
mod sandbox_token;
mod ssh_key;
mod ssh_public_key;
mod ssh_username;
mod stored_value;
mod template;
mod user;
mod variable_name;

pub use catalog_key::{ImageKey, SizeKey};
pub use email::Email;
pub use entry::{Attachment, Entry, EntryId, Owner, Shared, Target};
pub use exposure::{Audience, Exposure, Exposures, Origin, Share, Tunnel, TunnelPhase, TunnelRef};
pub use group_name::GroupName;
pub use handle::Handle;
pub use home_file::{FileMode, HomeFile, HomeFiles, HomePath};
pub use hostname::{Hostname, HostnamePreview, HostnameTemplates, TemplateInput, random_draw};
pub use image_reference::ImageReference;
pub use picture_url::PictureUrl;
pub use quantity::{bytes, cpu_millis, format_bytes, format_cpu};
pub(crate) use reach::refuse_repeated;
pub use reach::{Port, Protocol, ReachRequest, Reached};
pub use repository::Repository;
pub use resources::{Allocation, Resources};
pub use sandbox::{Sandbox, SandboxId, SandboxImage, SandboxStatus};
pub use sandbox_defaults::SandboxDefaults;
pub use sandbox_name::SandboxName;
pub use sandbox_token::{SandboxToken, TokenHash};
pub use ssh_key::SshKey;
pub use ssh_public_key::SshPublicKey;
pub use ssh_username::SshUsername;
pub use stored_value::{Glimpse, Kept, SecretId, SecretRef, StoredValue};
pub use template::Template;
pub use user::{Admin, Role, User, UserId, UserStatus};
pub use variable_name::VariableName;

const SLUG_MAX_LEN: usize = 32;

fn is_slug_char(c: char) -> bool {
    matches!(c, 'a'..='z' | '0'..='9' | '-')
}

fn is_slug(value: &str) -> bool {
    (1..=SLUG_MAX_LEN).contains(&value.len()) && value.chars().all(is_slug_char)
}
