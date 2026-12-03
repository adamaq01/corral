update exposures set audience = json_quote(audience) where audience is not null;

alter table exposures add column audience_pending integer not null default 0;
