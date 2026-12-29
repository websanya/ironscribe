-- A refund can arrive before its payment during recovery.
CREATE TABLE star_pending_refunds (
    telegram_payment_charge_id TEXT PRIMARY KEY NOT NULL
);

ALTER TABLE star_payments ADD COLUMN credits_remaining INTEGER NOT NULL DEFAULT 0
    CHECK (credits_remaining BETWEEN 0 AND 5);

-- Older versions kept one balance per mode and never revoked refunded grants.
-- Allocate the unspent balance to the newest purchases, then revoke refunds.
WITH grants AS (
    SELECT p.telegram_payment_charge_id, p.chat_id, p.created_at_ms,
           CASE WHEN p.product_kind = 'saga_1' THEN 1 ELSE 0 END AS saga,
           CASE WHEN p.product_kind = 'evening_5' THEN 5 ELSE 1 END AS quantity,
           CASE WHEN p.product_kind = 'saga_1' THEN e.saga_credits ELSE e.evening_credits END AS balance
    FROM star_payments p JOIN chat_entitlements e ON e.chat_id = p.chat_id
    WHERE p.product_kind IN ('evening_1', 'evening_5', 'saga_1')
), allocations AS (
    SELECT telegram_payment_charge_id, quantity,
           balance - COALESCE(SUM(quantity) OVER (
               PARTITION BY chat_id, saga ORDER BY created_at_ms DESC, telegram_payment_charge_id DESC
               ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING
           ), 0) AS available
    FROM grants
)
UPDATE star_payments
SET credits_remaining = CASE WHEN available <= 0 THEN 0
                             WHEN available >= quantity THEN quantity
                             ELSE CAST(available AS INTEGER) END
FROM allocations a
WHERE star_payments.telegram_payment_charge_id = a.telegram_payment_charge_id;

WITH revoked AS (
    SELECT chat_id,
           CAST(SUM(CASE WHEN product_kind IN ('evening_1', 'evening_5') THEN credits_remaining ELSE 0 END) AS INTEGER) AS evening,
           CAST(SUM(CASE WHEN product_kind = 'saga_1' THEN credits_remaining ELSE 0 END) AS INTEGER) AS saga
    FROM star_payments WHERE refunded AND credits_remaining > 0 GROUP BY chat_id
)
UPDATE chat_entitlements SET evening_credits = evening_credits - revoked.evening,
                             saga_credits = saga_credits - revoked.saga
FROM revoked WHERE chat_entitlements.chat_id = revoked.chat_id;

UPDATE star_payments SET credits_remaining = 0 WHERE refunded AND credits_remaining > 0;

CREATE INDEX idx_star_payments_unspent ON star_payments (chat_id, created_at_ms, telegram_payment_charge_id)
    WHERE credits_remaining > 0;
