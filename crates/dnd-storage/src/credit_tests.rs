use super::*;
use dnd_domain::model::CampaignMode::{Evening, Saga};

fn payment(chat_id: i64, product: &str, time: u64) -> StarPaymentRecord {
    StarPaymentRecord {
        telegram_payment_charge_id: uuid::Uuid::new_v4().to_string(),
        user_id: 7,
        chat_id,
        product_kind: product.into(),
        amount_xtr: match product {
            "evening_5" => 100,
            "saga_1" => 75,
            "tip_10" => 10,
            _ => 25,
        },
        payload: format!("v1:{product}:{chat_id}:7"),
        refunded: false,
        created_at_ms: time,
    }
}

async fn balance(db: &dyn Storage, chat: i64) -> (i32, i32) {
    let e = db.get_chat_entitlements(chat).await.unwrap();
    (e.evening_credits, e.saga_credits)
}

async fn exercise_credits(db: &dyn Storage, chat: i64) {
    for id in ["tip_10", "tip_25"] {
        let tip = payment(chat, id, 1);
        assert!(db.record_star_payment_idempotent(&tip).await.unwrap());
        assert_eq!(balance(db, chat).await, (0, 0));
        let (charge, amount, refunded) = db.claim_tip_alert(1, 2).await.unwrap().unwrap();
        assert_eq!(
            (&charge, amount, refunded),
            (&tip.telegram_payment_charge_id, tip.amount_xtr, false)
        );
        db.finish_tip_alert(&charge, 2).await.unwrap();
        db.mark_star_payment_refunded(&tip.telegram_payment_charge_id)
            .await
            .unwrap();
    }

    let early = payment(chat, "saga_1", 2);
    db.mark_star_payment_refunded(&early.telegram_payment_charge_id)
        .await
        .unwrap();
    assert!(!db.record_star_payment_idempotent(&early).await.unwrap());
    assert!(!db.record_star_payment_idempotent(&early).await.unwrap());
    let mut reversed = payment(chat, "evening_5", 3);
    reversed.refunded = true;
    assert!(!db.record_star_payment_idempotent(&reversed).await.unwrap());
    assert_eq!(balance(db, chat).await, (0, 0));

    let spent = payment(chat, "evening_1", 4);
    let pack = payment(chat, "evening_5", 5);
    let other = payment(chat, "evening_1", 6);
    let saga = payment(chat, "saga_1", 7);
    for p in [&other, &pack, &saga, &spent] {
        assert!(db.record_star_payment_idempotent(p).await.unwrap());
        assert!(!db.record_star_payment_idempotent(p).await.unwrap());
    }
    for _ in 0..3 {
        assert!(db.consume_chat_credit(chat, Evening).await.unwrap());
    }
    db.mark_star_payment_refunded(&spent.telegram_payment_charge_id)
        .await
        .unwrap();
    assert_eq!(balance(db, chat).await, (4, 1));
    let id = &pack.telegram_payment_charge_id;
    let (a, b) = tokio::join!(
        db.mark_star_payment_refunded(id),
        db.mark_star_payment_refunded(id)
    );
    a.unwrap();
    b.unwrap();
    assert!(!db.record_star_payment_idempotent(&pack).await.unwrap());
    assert_eq!(balance(db, chat).await, (1, 1));
    let (a, b) = tokio::join!(
        db.consume_chat_credit(chat, Evening),
        db.consume_chat_credit(chat, Evening)
    );
    assert_ne!(a.unwrap(), b.unwrap());
    assert_eq!(balance(db, chat).await, (0, 1));
    db.mark_star_payment_refunded(&saga.telegram_payment_charge_id)
        .await
        .unwrap();
    assert!(!db.consume_chat_credit(chat, Saga).await.unwrap());

    let racing = payment(chat, "evening_5", 8);
    let (record, refund) = tokio::join!(
        db.record_star_payment_idempotent(&racing),
        db.mark_star_payment_refunded(&racing.telegram_payment_charge_id)
    );
    record.unwrap();
    refund.unwrap();
    assert_eq!(balance(db, chat).await, (0, 0));

    let last = payment(chat, "saga_1", 9);
    db.record_star_payment_idempotent(&last).await.unwrap();
    let (spent, refund) = tokio::join!(
        db.consume_chat_credit(chat, Saga),
        db.mark_star_payment_refunded(&last.telegram_payment_charge_id)
    );
    spent.unwrap();
    refund.unwrap();
    assert_eq!(balance(db, chat).await, (0, 0));
}

async fn exercise_tip_alerts(db: &dyn Storage, chat: i64) {
    let tip = payment(chat, "tip_10", 11);
    let id = &tip.telegram_payment_charge_id;
    assert!(db.record_star_payment_idempotent(&tip).await.unwrap());
    assert!(!db.record_star_payment_idempotent(&tip).await.unwrap());
    let (a, b) = tokio::join!(db.claim_tip_alert(100, 200), db.claim_tip_alert(100, 200));
    let claimed: Vec<_> = [a.unwrap(), b.unwrap()].into_iter().flatten().collect();
    assert_eq!(claimed, [(id.clone(), 10, false)]);
    assert!(db.claim_tip_alert(199, 300).await.unwrap().is_none());

    // A worker that died after claiming must not block delivery forever.
    assert_eq!(
        db.claim_tip_alert(200, 300).await.unwrap(),
        Some((id.clone(), 10, false))
    );
    db.finish_tip_alert(id, 200).await.unwrap();
    assert_eq!(
        db.claim_tip_alert(300, 400).await.unwrap(),
        Some((id.clone(), 10, false))
    );
    db.finish_tip_alert(id, 400).await.unwrap();
    assert!(!db.record_star_payment_idempotent(&tip).await.unwrap());

    let refunded = payment(chat, "tip_25", 12);
    db.record_star_payment_idempotent(&refunded).await.unwrap();
    db.mark_star_payment_refunded(&refunded.telegram_payment_charge_id)
        .await
        .unwrap();
    let rid = &refunded.telegram_payment_charge_id;
    assert_eq!(
        db.claim_tip_alert(500, 600).await.unwrap(),
        Some((rid.clone(), 25, true))
    );
    db.finish_tip_alert(rid, 600).await.unwrap();
    db.mark_star_payment_refunded(rid).await.unwrap();
    let early = payment(chat, "tip_10", 13);
    db.mark_star_payment_refunded(&early.telegram_payment_charge_id)
        .await
        .unwrap();
    assert!(!db.record_star_payment_idempotent(&early).await.unwrap());
    let rid = &early.telegram_payment_charge_id;
    assert_eq!(
        db.claim_tip_alert(700, 800).await.unwrap(),
        Some((rid.clone(), 10, true))
    );
    db.finish_tip_alert(rid, 800).await.unwrap();
    assert!(db.claim_tip_alert(900, 1000).await.unwrap().is_none());
    assert_eq!(balance(db, chat).await, (0, 0));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_credits() {
    let db = sqlite::SqliteStorage::new("sqlite::memory:").await.unwrap();
    db.migrate().await.unwrap();
    exercise_credits(&db, 7).await;
    exercise_tip_alerts(&db, 7).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_credits_when_configured() {
    let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
        return;
    };
    let db = postgres::PostgresStorage::new(&url).await.unwrap();
    db.migrate().await.unwrap();
    let chat = i64::from_le_bytes(uuid::Uuid::new_v4().as_bytes()[..8].try_into().unwrap());
    exercise_credits(&db, chat).await;
    exercise_tip_alerts(&db, chat).await;
}
