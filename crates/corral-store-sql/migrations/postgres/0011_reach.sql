alter table sandboxes drop column idle_timeout_secs;

alter table sandboxes drop column keep_awake_until;

alter table sandboxes add column reach_ports text null;

alter table sandboxes add column reach_changed_at timestamptz;

alter table sandboxes add column reach_applied text null;
