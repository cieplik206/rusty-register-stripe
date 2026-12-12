use laravel::db::{Transaction, col};

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("stripe_payments", |table| {
            table.id();
            table.integer("order_id").unique();
            table.foreign(["order_id"]).references("orders", ["id"]).cascade_on_delete();
            table.string("reference").length(80).unique();
            table.big_integer("amount");
            table.string("currency").length(3);
            table.string("mode").length(4);
            table.string("state").length(16).default("awaiting");
            table.big_integer("current_session_id").nullable();
            table.big_integer("paid_session_id").nullable().unique();
            table.string("payment_intent").length(255).nullable().unique();
            table.timestamp("paid_at").nullable();
            table.timestamps();
            table.check("stripe_payments_state_check", col("state").is_in(["awaiting", "paid"]));
            table.check("stripe_payments_mode_check", col("mode").is_in(["test", "live"]));
            table.check("stripe_payments_amount_check", col("amount").ge(1));
        })
        .await?;

    tx.schema()
        .create("stripe_checkout_sessions", |table| {
            table.id();
            table.foreign_id("payment_id").references("stripe_payments").cascade_on_delete();
            table.integer("order_id").index();
            table.integer("number");
            table.string("idempotency_key").length(64).unique();
            table.string("session_id").length(255).nullable().unique();
            table.string("coupon_id").length(255).nullable();
            table.string("status").length(16);
            table.string("payment_status").length(32).nullable();
            table.text("url").nullable();
            table.big_integer("expires_at").nullable();
            table.timestamps();
            table.unique(["payment_id", "number"]);
            table.check(
                "stripe_checkout_sessions_status_check",
                col("status").is_in(["sending", "uncertain", "failed", "open", "complete", "expired"]),
            );
        })
        .await?;

    tx.schema()
        .create("stripe_events", |table| {
            table.id();
            table.string("event_id").length(255).unique();
            table.string("type").length(64);
            table.boolean("livemode").default(false);
            table.integer("order_id").nullable().index();
            table.string("outcome").length(40);
            table.timestamps();
        })
        .await
}
