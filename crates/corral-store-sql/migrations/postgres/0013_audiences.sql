update exposures set audience = to_json(audience)::text where audience is not null;
