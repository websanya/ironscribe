use std::sync::Arc;
use std::time::Duration;

use dnd_domain::model::Campaign;
use dnd_domain::window::ActionWindow;
use serde_json::{Value, json};
use teloxide::{
    adaptors::throttle::Limits,
    prelude::Requester,
    types::{CallbackQuery, Message},
};

use crate::bot::{BotContext, handle_callback, handle_reply_action, now_ms};
use crate::delivery::{deliver_resolution_with_outbox, send_started_oneshot};
use crate::target::ChatTarget;
use crate::{TgBot, build_styled_bot_at};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub struct ChatPlayback {
    url: reqwest::Url,
    client: reqwest::Client,
    bot: TgBot,
    ctx: Arc<BotContext>,
    target: ChatTarget,
    callback_id: u64,
}

impl ChatPlayback {
    pub fn new(url: &str, ctx: Arc<BotContext>, chat_id: i64) -> Result<Self> {
        let url = reqwest::Url::parse(url)?;
        if url.scheme() != "http" || url.host_str() != Some("127.0.0.1") {
            return Err("playtest Bot API must be on IPv4 loopback".into());
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()?;
        let bot = build_styled_bot_at(
            "123:playtest".into(),
            client.clone(),
            ctx.metrics.clone(),
            Some(url.clone()),
            // The scripted player can produce a whole chat's traffic in one second.
            Limits {
                messages_per_sec_chat: 1_000,
                messages_per_min_chat: 1_000,
                messages_per_min_channel_or_supergroup: 1_000,
                messages_per_sec_overall: 1_000,
            },
        );
        Ok(Self {
            url,
            client,
            bot,
            ctx,
            target: ChatTarget::from_db(chat_id, None),
            callback_id: 0,
        })
    }

    pub async fn opening(&self, campaign: &Campaign, window: &ActionWindow) -> Result<()> {
        self.ctx.set_bot_id(self.bot.get_me().await?.id);
        send_started_oneshot(
            &self.bot,
            self.target,
            &self.ctx,
            campaign,
            window,
            self.target.chat_id.0 > 0,
            now_ms(),
        )
        .await?;
        Ok(())
    }

    pub async fn messages(&self) -> Result<Vec<Value>> {
        Ok(self
            .client
            .get(self.url.join("messages")?)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    pub async fn reply(&self, user: i64, text: &str, prompt: &Value) -> Result<i64> {
        let message: Message = self
            .client
            .post(self.url.join("receive")?)
            .json(&json!({"message": {
                "date": 1_700_000_000,
                "from": {"id": user, "is_bot": false, "first_name": format!("Игрок {user}")},
                "chat": prompt["chat"], "text": text, "reply_to_message": prompt,
            }}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let id = i64::from(message.id.0);
        handle_reply_action(self.bot.clone(), message, self.ctx.clone()).await?;
        Ok(id)
    }

    pub async fn click(&mut self, user: i64, message: &Value, button: &Value) -> Result<()> {
        self.callback_id += 1;
        let query: CallbackQuery = self
            .client
            .post(self.url.join("receive")?)
            .json(&json!({"label": button["text"], "callback_query": {
                "id": self.callback_id.to_string(), "chat_instance": "playtest",
                "from": {"id": user, "is_bot": false, "first_name": format!("Игрок {user}")},
                "message": message, "data": button["callback_data"],
            }}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        handle_callback(self.bot.clone(), query, self.ctx.clone()).await?;
        Ok(())
    }

    pub async fn advance_deadline(&self, window: &ActionWindow) -> Result<()> {
        let resolutions = self
            .ctx
            .coordinator
            .sweep_expired_windows(window.deadline_ms)
            .await?;
        if resolutions.is_empty() {
            return Err("playtest deadline produced no resolution".into());
        }
        for resolution in resolutions {
            deliver_resolution_with_outbox(&self.bot, self.target, &self.ctx, &resolution).await;
        }
        Ok(())
    }

    pub async fn finish(&self) {
        self.ctx
            .tasks
            .wait_for_current_tasks(Duration::from_secs(75))
            .await;
    }

    pub async fn wait_for_turn(&self, window: &ActionWindow) -> Result<()> {
        let ctx = &self.ctx;
        tokio::time::timeout(Duration::from_secs(75), async {
            while ctx
                .coordinator
                .storage
                .get_open_window(&window.campaign_id)
                .await?
                .is_some_and(|current| current.id == window.id)
            {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            // Resolution commits before the bot finishes delivery.
            let lock = ctx.campaign_resolve_lock(&window.campaign_id).await;
            let _delivery = lock.lock().await;
            Ok::<_, dnd_storage::StorageError>(())
        })
        .await??;
        Ok(())
    }
}
