-- Only newly recorded tips need an alert. NULL also marks delivered alerts.
ALTER TABLE star_payments ADD COLUMN tip_alert_after_ms BIGINT;

CREATE INDEX star_payments_tip_alert_due
    ON star_payments (tip_alert_after_ms)
    WHERE tip_alert_after_ms IS NOT NULL;
