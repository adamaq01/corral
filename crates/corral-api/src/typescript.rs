use std::collections::BTreeMap;

use ts_rs::{Config, TS, TypeVisitor};

use crate::dto::{
    AllowanceChange, AudienceChange, CatalogChangeDto, CatalogDto, CatalogSettings,
    ConfirmDeletion, DeleteFromInside, ExposeChange, HostnamePreviewRequest, HostnamePreviewsDto,
    HostnameTemplatesChange, KeyDto, LimitsChangeDto, LimitsSettings, Me, NewKey, OwnedSandbox,
    PublicSettingsChangeDto, PublicSettingsDto, ReachSettingsChangeDto, ReachSettingsDto,
    RegistriesSettings, RegistryChangeDto, SandboxDetailsDto, SandboxDto, ScheduledDeletion,
    UserDto, Wake,
};
use crate::error::ErrorBody;
use crate::provider::ProviderListing;
use crate::setup_dto::{
    AttachedDto, EntryChangeDto, EntryDto, NewEntryDto, NewSharedEntryDto, PreviewDto,
    SharedEntryChangeDto, SharedEntryDto, ValueInput,
};
use corral_core::app::{CreateSandbox, FILE_LIMIT, VARIABLE_LIMIT};
use corral_core::domain::{ReachRequest, SandboxDefaults, SandboxStatus};

/// TypeScript declarations of the types the API takes and answers with, and of every type they
/// use, for the web UI.
pub struct TypeScript {
    config: Config,
    declarations: BTreeMap<String, String>,
}

impl TypeScript {
    /// The API's own types; providers add the types of their routes.
    #[must_use]
    pub fn api() -> Self {
        let mut types = Self {
            config: Config::new(),
            declarations: BTreeMap::new(),
        };
        types
            .add::<Me>()
            .add::<CatalogDto>()
            .add::<CreateSandbox>()
            .add::<SandboxDefaults>()
            .add::<SandboxDto>()
            .add::<SandboxStatus>()
            .add::<ReachRequest>()
            .add::<ExposeChange>()
            .add::<AudienceChange>()
            .add::<Wake>()
            .add::<ConfirmDeletion>()
            .add::<ScheduledDeletion>()
            .add::<DeleteFromInside>()
            .add::<OwnedSandbox>()
            .add::<SandboxDetailsDto>()
            .add::<NewKey>()
            .add::<KeyDto>()
            .add::<EntryDto>()
            .add::<NewEntryDto>()
            .add::<EntryChangeDto>()
            .add::<ValueInput>()
            .add::<AttachedDto>()
            .add::<PreviewDto>()
            .add::<SharedEntryDto>()
            .add::<NewSharedEntryDto>()
            .add::<SharedEntryChangeDto>()
            .add::<UserDto>()
            .add::<AllowanceChange>()
            .add::<HostnameTemplatesChange>()
            .add::<HostnamePreviewRequest>()
            .add::<HostnamePreviewsDto>()
            .add::<CatalogSettings>()
            .add::<CatalogChangeDto>()
            .add::<LimitsSettings>()
            .add::<LimitsChangeDto>()
            .add::<ReachSettingsDto>()
            .add::<ReachSettingsChangeDto>()
            .add::<PublicSettingsDto>()
            .add::<PublicSettingsChangeDto>()
            .add::<RegistriesSettings>()
            .add::<RegistryChangeDto>()
            .add::<ProviderListing>()
            .add::<ErrorBody>()
            .limit(
                "FILE_LIMIT",
                "The most bytes a setup file may hold.",
                FILE_LIMIT,
            )
            .limit(
                "VARIABLE_LIMIT",
                "The most bytes one variable may take as `NAME=value` with a terminating NUL.",
                VARIABLE_LIMIT,
            );
        types
    }

    pub fn add<T: TS + 'static>(&mut self) -> &mut Self {
        self.visit::<T>();
        self
    }

    /// A limit the API enforces, for forms to check before sending.
    pub fn limit(&mut self, name: &str, docs: &str, value: usize) -> &mut Self {
        self.declarations.insert(
            name.to_owned(),
            format!("/**\n * {docs}\n */\nexport const {name} = {value};"),
        );
        self
    }

    /// One module declaring every type, by name.
    #[must_use]
    pub fn render(&self) -> String {
        let mut module = String::from(
            "// Generated from the Rust API types by ts-rs. Do not edit: regenerate with\n\
             // CORRAL_WRITE_TYPES=1 cargo test -p corral-server web_types\n",
        );
        for declaration in self.declarations.values() {
            module.push('\n');
            for line in declaration.lines() {
                module.push_str(line.trim_end());
                module.push('\n');
            }
        }
        module
    }
}

impl TypeVisitor for TypeScript {
    fn visit<T: TS + 'static + ?Sized>(&mut self) {
        // Only declarable types have an output path; the rest, such as `string`, are inlined.
        if T::output_path().is_none() {
            return;
        }
        let name = T::ident(&self.config);
        if self.declarations.contains_key(&name) {
            return;
        }
        let declaration = format!(
            "{}export {}",
            T::docs().unwrap_or_default(),
            T::decl(&self.config)
        );
        self.declarations.insert(name, declaration);
        T::visit_dependencies(self);
    }
}
