-- Persist the Argon2id cost parameters per environment. Until now they were
-- hardcoded constants in apiovnia-crypto, which meant raising the baseline in
-- a later release would re-derive a different key for already-sealed envs and
-- lock users out of their own data. Storing the params per env lets each one
-- be opened with exactly what it was sealed under.
--
-- All nullable: a plaintext (unencrypted) env has no KDF params, and legacy
-- rows keep working.
ALTER TABLE environments ADD COLUMN kdf_mem_kib     INTEGER;
ALTER TABLE environments ADD COLUMN kdf_iters       INTEGER;
ALTER TABLE environments ADD COLUMN kdf_parallelism INTEGER;

-- Backfill envs sealed before this migration with the parameters they were
-- ACTUALLY sealed under (the previously-hardcoded OWASP 2024 baseline). Safe:
-- those constants never changed between Phase 6 and this migration.
UPDATE environments
SET kdf_mem_kib = 19456, kdf_iters = 2, kdf_parallelism = 1
WHERE is_encrypted = 1;
