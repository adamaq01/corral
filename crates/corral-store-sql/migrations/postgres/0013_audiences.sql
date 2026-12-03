update exposures set audience = to_json(audience)::text where audience is not null;

alter table exposures add column audience_pending boolean not null default false;
