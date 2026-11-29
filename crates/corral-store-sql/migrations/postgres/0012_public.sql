create table exposures (
    sandbox_id text not null references sandboxes on delete cascade,
    port integer not null,
    protocol text not null,
    kind text not null check (kind in ('hostname', 'private')),
    origin text,
    insecure boolean not null,
    audience text,
    hostname text unique,
    pending boolean not null,
    removing boolean not null,
    primary key (sandbox_id, port, protocol),
    check ((kind = 'hostname') = (hostname is not null and origin is not null and audience is not null))
);

alter table sandboxes add column tunnel_id text;

alter table sandboxes add column tunnel_token_secret uuid;

alter table sandboxes add column tunnel_phase text;

alter table sandboxes add column private_address text;

alter table sandboxes add column ingress_version bigint not null default 0;

alter table sandboxes add column ingress_pending boolean not null default false;

alter table sandboxes add column connector_applied boolean not null default false;

create unique index sandboxes_private_address on sandboxes (private_address);

alter table users add column hostname_templates text;
