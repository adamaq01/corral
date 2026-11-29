create table exposures (
    sandbox_id text not null references sandboxes on delete cascade,
    port integer not null,
    protocol text not null,
    kind text not null check (kind in ('hostname', 'private')),
    origin text,
    insecure integer not null,
    audience text,
    hostname text unique,
    pending integer not null,
    removing integer not null,
    primary key (sandbox_id, port, protocol),
    check ((kind = 'hostname') = (hostname is not null and origin is not null and audience is not null))
) strict;

alter table sandboxes add column tunnel_id text;

alter table sandboxes add column tunnel_token_secret blob;

alter table sandboxes add column tunnel_phase text;

alter table sandboxes add column private_address text;

alter table sandboxes add column ingress_version integer not null default 0;

alter table sandboxes add column ingress_pending integer not null default 0;

alter table sandboxes add column connector_applied integer not null default 0;

create unique index sandboxes_private_address on sandboxes (private_address);

alter table users add column hostname_templates text;
