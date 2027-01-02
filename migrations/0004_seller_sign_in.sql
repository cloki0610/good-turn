-- Every secret here is stored as its SHA-256 hash, so a copy of the database signs nobody in.

-- A sign-in that has gone to Google and not come back yet.
CREATE TABLE sign_ins (
    state_hash bytea PRIMARY KEY,
    nonce      text NOT NULL,
    verifier   text NOT NULL,
    return_to  text NOT NULL,
    expires_at timestamptz NOT NULL
);

-- A seller signed in to the website in one browser.
CREATE TABLE web_sessions (
    token_hash bytea PRIMARY KEY,
    seller_id  bigint NOT NULL REFERENCES sellers (id),
    expires_at timestamptz NOT NULL
);

-- An AI app that a seller let into their store. Deleting the row ends its access at once.
CREATE TABLE app_access (
    id                 bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    seller_id          bigint NOT NULL REFERENCES sellers (id),
    client_id          text NOT NULL,
    app_name           text NOT NULL,
    approved_at        timestamptz NOT NULL DEFAULT now(),
    redirect_uri       text NOT NULL,
    code_hash          bytea NOT NULL UNIQUE,
    code_challenge     text NOT NULL,
    code_expires_at    timestamptz NOT NULL,
    -- All of these are set when the app trades its code in.
    access_hash        bytea UNIQUE,
    access_expires_at  timestamptz,
    refresh_hash       bytea UNIQUE,
    refresh_expires_at timestamptz,
    -- The one before. If it turns up again, somebody has a copy.
    spent_refresh_hash bytea UNIQUE
);
CREATE INDEX app_access_seller ON app_access (seller_id);
