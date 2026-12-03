update exposures set audience = json_quote(audience) where audience is not null;
