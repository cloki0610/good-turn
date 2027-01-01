-- Every price is in pounds, so an item no longer names its own currency.
-- Amounts are not converted.
ALTER TABLE items DROP COLUMN currency;

-- NULL means the store has not set it yet. It never means free.
ALTER TABLE items ADD COLUMN postage_minor bigint CHECK (postage_minor BETWEEN 0 AND 100000000);
