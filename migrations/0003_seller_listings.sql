-- Sellers keep their own stores. A seller is known by the sign-in provider's
-- permanent id for them, never by an email address, which can change hands.
CREATE TABLE sellers (
    id         bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    provider   text NOT NULL,
    subject    text NOT NULL CHECK (length(subject) BETWEEN 1 AND 255),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (provider, subject)
);

-- One store for each seller. The sample store has no seller, so nobody can change it.
ALTER TABLE stores
    ADD COLUMN seller_id     bigint UNIQUE REFERENCES sellers (id),
    ADD COLUMN contact_email text CHECK (length(contact_email) <= 254),
    ADD COLUMN returns_terms text CHECK (length(returns_terms) <= 1000);

ALTER TABLE items
    ALTER COLUMN category DROP NOT NULL,
    ALTER COLUMN price_minor DROP NOT NULL,
    -- The seller's own words on where the item came from.
    ADD COLUMN source text CHECK (length(source) BETWEEN 1 AND 200),
    -- The seller says there are none. An empty list alone only means none are recorded.
    ADD COLUMN no_known_faults boolean NOT NULL DEFAULT false,
    -- Never part of a listing, a search result or an answer to a buyer's agent.
    ADD COLUMN payment_link text CHECK (length(payment_link) <= 300),
    -- Set when the owner has confirmed the link on a signed-in page.
    ADD COLUMN payment_link_confirmed boolean NOT NULL DEFAULT false,
    -- When the seller last said that the item is for sale.
    ADD COLUMN confirmed_at timestamptz,
    -- Goes up with every change, so a seller can only publish what they were shown.
    ADD COLUMN version integer NOT NULL DEFAULT 1,
    -- A draft may be unfinished. Anything a buyer can read has these facts.
    ADD CONSTRAINT items_finished CHECK (status = 'draft' OR (category IS NOT NULL AND price_minor IS NOT NULL)),
    ADD CONSTRAINT items_faults_agree CHECK (NOT (no_known_faults AND cardinality(faults) > 0)),
    ADD CONSTRAINT items_link_to_confirm CHECK (payment_link IS NOT NULL OR NOT payment_link_confirmed);

-- A link takes one payment, so it belongs to one item.
CREATE UNIQUE INDEX items_payment_link ON items (payment_link) WHERE payment_link IS NOT NULL;

-- Every change a seller's AI app makes, with the listing as it was before.
CREATE TABLE listing_changes (
    id        bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    item_id   bigint NOT NULL REFERENCES items (id),
    seller_id bigint NOT NULL REFERENCES sellers (id),
    action    text NOT NULL,
    before    jsonb,
    made_at   timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX listing_changes_item ON listing_changes (item_id, id);
