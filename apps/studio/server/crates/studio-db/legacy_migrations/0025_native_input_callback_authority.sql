-- Internal native continuations can request input without a human delivery ID.
-- Capture still requires the exact committed emitting-step authority proof;
-- the direct-human fallback continues to require an authenticated delivery.
ALTER TABLE intelligence_native_inputs
    DROP CONSTRAINT intelligence_native_inputs_delivery_ids_check;
ALTER TABLE intelligence_native_inputs
    ADD CONSTRAINT intelligence_native_inputs_delivery_ids_check
    CHECK (cardinality(delivery_ids) BETWEEN 0 AND 100);
