-- Tables and indexes only. Shop content is loaded separately, see src/seed.rs.

-- Lets a search with a typing mistake still find the closest titles.
CREATE EXTENSION IF NOT EXISTS pg_trgm;

-- Every item belongs to a store. Good Turn's own stock is the first one.
CREATE TABLE stores (
    slug   text PRIMARY KEY CHECK (slug ~ '^[a-z0-9]+(-[a-z0-9]+)*$' AND length(slug) <= 60),
    name   text NOT NULL CHECK (length(name) BETWEEN 1 AND 80),
    status text NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'live', 'paused', 'closed'))
);

CREATE TABLE categories (
    slug     text PRIMARY KEY CHECK (slug ~ '^[a-z0-9]+(-[a-z0-9]+)*$'),
    name     text NOT NULL,
    position integer NOT NULL
);

CREATE TABLE items (
    -- Internal only. It would reveal how many items exist, so it never leaves the service.
    id           bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- The first 12 hex digits of a v4 UUID are all random.
    public_id    text NOT NULL UNIQUE DEFAULT substr(replace(gen_random_uuid()::text, '-', ''), 1, 12),
    store_slug   text NOT NULL REFERENCES stores (slug) ON UPDATE CASCADE,
    sku          text NOT NULL CHECK (length(sku) <= 60),
    category     text NOT NULL REFERENCES categories (slug) ON UPDATE CASCADE,
    status       text NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'available', 'held', 'sold')),
    title        text NOT NULL CHECK (length(title) BETWEEN 1 AND 120),
    description  text NOT NULL CHECK (length(description) <= 4000),
    price_minor  bigint NOT NULL CHECK (price_minor BETWEEN 0 AND 100000000),
    currency     text NOT NULL DEFAULT 'USD' CHECK (currency IN ('USD', 'GBP')),
    -- NULL means nobody has graded it yet. It is never a guess.
    condition    text CHECK (condition IN ('new', 'like-new', 'good', 'fair', 'for-parts')),
    size         text CHECK (length(size) BETWEEN 1 AND 20),
    measurements text CHECK (length(measurements) <= 120),
    faults       text[] NOT NULL DEFAULT '{}' CHECK (cardinality(faults) <= 20),
    unknowns     text[] NOT NULL DEFAULT '{}' CHECK (cardinality(unknowns) <= 20),
    photo        text CHECK (photo ~ '^[A-Za-z0-9_-]+\.(jpg|webp)$'),
    created_at   timestamptz NOT NULL DEFAULT now(),
    -- Faults are left out on purpose: a search for "scuffed" should not reward scuffed items.
    search_text  tsvector NOT NULL GENERATED ALWAYS AS (
        setweight(to_tsvector('english'::regconfig, title), 'A') ||
        setweight(to_tsvector('english'::regconfig, coalesce(size, '')), 'B') ||
        setweight(to_tsvector('english'::regconfig, description), 'C')
    ) STORED,
    UNIQUE (store_slug, sku)
);

CREATE INDEX items_search_text ON items USING gin (search_text);
CREATE INDEX items_title_trgm ON items USING gin (title gin_trgm_ops);
CREATE INDEX items_newest ON items (created_at DESC, id DESC) WHERE status = 'available';
CREATE INDEX items_price ON items (price_minor, id) WHERE status = 'available';
