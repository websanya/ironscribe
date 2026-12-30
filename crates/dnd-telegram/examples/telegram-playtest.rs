use std::{env, error::Error, fs, io, sync::Arc};

use dnd_ai::openai::{OpenAiCompatibleProvider, OpenAiConfig};
use dnd_domain::{
    event::GameEvent,
    model::{CampaignId, CampaignMode, CampaignTone, UserId},
    scenario::starter_oneshot_ashen_dawn,
    window::{ActionWindow, PlayerSlotState, WindowKind, WindowPreset},
};
use dnd_engine::{TurnCoordinator, coordinator::OneshotMode};
use dnd_map::{GridMap, render_png};
use dnd_storage::{Storage, sqlite::SqliteStorage};
use dnd_telegram::{
    CB_PREFIX_DETAILS, CB_PREFIX_JOIN, CB_PREFIX_ROLL, CB_PREFIX_SCENE_ACT, CB_PREFIX_VOTE,
    bot::BotContext, playtest::ChatPlayback,
};
use dnd_telemetry::Metrics;
use serde::Deserialize;
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

#[derive(Deserialize)]
struct Options {
    campaign: CampaignMode,
    tone: CampaignTone,
    preset: WindowPreset,
    generated: bool,
    theme: Option<String>,
    players: usize,
    deadline: bool,
}

fn emit(entry: &Value) {
    println!("{entry}");
}

fn setting(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.is_empty())
}

fn main() -> Result<()> {
    // Use the same handler-worker stack size as the deployed bot.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(8 * 1024 * 1024)
        .enable_all()
        .build()?;
    runtime.block_on(async { tokio::spawn(Box::pin(run_and_report())).await })?;
    Ok(())
}

async fn run_and_report() {
    if let Err(error) = Box::pin(run()).await {
        let detail = ["LLM_API_KEY", "LLM_BASE_URL", "HTTP_PROXY"]
            .into_iter()
            .filter_map(setting)
            .fold(error.to_string(), |text, value| {
                text.replace(&value, "[скрыто]")
            });
        emit(&json!({"kind": "error", "text": detail}));
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let options: Options = serde_json::from_reader(io::stdin().lock())?;
    if !(1..=3).contains(&options.players) {
        return Err("нужно от одного до трёх игроков".into());
    }
    let llm = Arc::new(OpenAiCompatibleProvider::new(OpenAiConfig {
        base_url: env::var("LLM_BASE_URL")?,
        api_key: env::var("LLM_API_KEY")?.into(),
        allow_private_urls: setting("LLM_ALLOW_PRIVATE_URLS")
            .is_some_and(|value| value.eq_ignore_ascii_case("true")),
        timeout_secs: 60,
        proxy_url: setting("HTTP_PROXY"),
    })?);
    let image_model = setting("LLM_MODEL_IMAGE");
    let storage = Arc::new(SqliteStorage::new("sqlite::memory:").await?);
    storage.migrate().await?;
    let model = setting("LLM_MODEL_DM")
        .or_else(|| setting("LLM_MODEL"))
        .ok_or("укажите LLM_MODEL_DM или LLM_MODEL в .env.dev")?;
    let dm_effort = setting("LLM_REASONING_EFFORT");
    let engine = Arc::new(
        TurnCoordinator::new(
            storage,
            llm.clone(),
            model.clone(),
            starter_oneshot_ashen_dawn(),
        )
        .with_router_model(setting("LLM_MODEL_ROUTER").unwrap_or_else(|| model.clone()))
        .with_builder_model(setting("LLM_MODEL_BUILDER").unwrap_or(model))
        .with_builder_reasoning_effort(
            setting("LLM_REASONING_EFFORT_BUILDER")
                .or_else(|| dm_effort.as_ref().map(|_| "low".to_owned())),
        )
        .with_dm_reasoning_effort(dm_effort),
    );
    let mode = if options.generated {
        OneshotMode::Generated {
            theme: options.theme.as_deref(),
        }
    } else {
        OneshotMode::Starter
    };
    emit(&json!({"kind": "stage", "text": "Подготовка приключения"}));
    let chat_id = if options.players == 1 { 1 } else { -777_001 };
    let now = u64::try_from(std::time::UNIX_EPOCH.elapsed()?.as_millis())?;
    let (campaign, window) = engine
        .start_oneshot_with_length_and_tone(
            chat_id,
            None,
            UserId(1),
            options.preset,
            mode,
            options.campaign,
            options.tone,
            now,
        )
        .await?;
    let mut ctx = BotContext::new(engine.clone(), Arc::new(Metrics::new("playtest", "sqlite")))
        .with_illustrated_chats(vec![chat_id]);
    if let Some(model) = image_model {
        ctx = ctx
            .with_image_generator(llm, model)
            .with_live_illustrated_chats(vec![chat_id]);
    }
    let mut chat = ChatPlayback::new(&env::var("PLAYTEST_BOT_API")?, Arc::new(ctx), chat_id)?;
    chat.opening(&campaign, &window).await?;
    let messages = chat.messages().await?;
    let (opening, _) =
        find_button(&messages, CB_PREFIX_JOIN, None, 0).ok_or("нет карточки выбора героя")?;
    for (index, button) in buttons(opening, CB_PREFIX_JOIN)
        .into_iter()
        .take(options.players)
        .enumerate()
    {
        chat.click(i64::try_from(index)? + 1, opening, button)
            .await?;
    }
    let id = &campaign.id;
    emit(&json!({"kind": "stage", "text": campaign.name}));
    for hero in engine.storage.list_characters(id).await? {
        emit(
            &json!({"kind": "hero", "name": hero.name, "hp": hero.hp_current, "max": hero.hp_max}),
        );
    }
    let result = drive(&engine, id, &options, &mut chat).await;
    chat.finish().await;
    result
}

fn buttons<'a>(message: &'a Value, prefix: &str) -> Vec<&'a Value> {
    message["reply_markup"]["inline_keyboard"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_array)
        .flatten()
        .filter(|b| {
            b["callback_data"]
                .as_str()
                .is_some_and(|s| s.starts_with(prefix))
        })
        .collect()
}

fn find_button<'a>(
    messages: &'a [Value],
    prefix: &str,
    reply: Option<i64>,
    index: usize,
) -> Option<(&'a Value, &'a Value)> {
    messages
        .iter()
        .rev()
        .filter(|m| reply.is_none_or(|id| m["reply_to_message"]["message_id"] == id))
        .find_map(|m| buttons(m, prefix).get(index).map(|&button| (m, button)))
}

async fn drive(
    engine: &TurnCoordinator,
    id: &CampaignId,
    options: &Options,
    chat: &mut ChatPlayback,
) -> Result<()> {
    for step in 1..=options.campaign.default_max_windows() {
        let window = engine
            .storage
            .get_open_window(id)
            .await?
            .ok_or("нет игрового окна")?;
        let scenario = engine.scenario_for_campaign(id).await?;
        let prompt_id = window
            .scoreboard_message_id
            .ok_or("нет опубликованной игровой карточки")?;
        let messages = chat.messages().await?;
        let prompt = messages
            .iter()
            .find(|msg| msg["message_id"] == prompt_id)
            .ok_or("игровая карточка отсутствует в записи")?;
        emit(
            &json!({"kind": "window", "step": step, "scene": window.scene_id,
                     "act": scenario.current_act, "intro": "", "window": window.kind}),
        );
        if step == 1 {
            if scenario.id == "ashen-dawn" {
                fs::create_dir_all("assets")?;
                fs::write(
                    "assets/tavern.png",
                    render_png(&GridMap::starter_tavern_plan())?,
                )?;
                emit(
                    &json!({"kind": "image", "path": "assets/tavern.png", "text": "План таверны"}),
                );
            }
            chat.reply(1, "Что здесь угрожает нам прямо сейчас?", prompt)
                .await?;
        }
        let starter = scenario.id == "ashen-dawn" && scenario.current_act == 1;
        submit_turn(chat, &window, prompt, starter, options.deadline, step).await?;
        let next = engine.scenario_for_campaign(id).await?;
        let next_act = (next.current_act != scenario.current_act).then_some(next.current_act);
        emit(
            &json!({"kind": "resolution", "text": "", "rolls": [], "changes": [],
                     "next_scene": "", "next_act": next_act}),
        );
        let party = engine.storage.list_characters(id).await?;
        let health: Vec<_> = party
            .iter()
            .map(|hero| {
                json!({
                    "name": hero.name, "hp": hero.hp_current, "max": hero.hp_max
                })
            })
            .collect();
        emit(&json!({"kind": "health", "party": health}));
        let events = engine.storage.list_events(id, 0, 1000).await?;
        if let Some((outcome, summary)) =
            events
                .into_iter()
                .rev()
                .find_map(|entry| match entry.event {
                    GameEvent::CampaignFinished {
                        outcome, summary, ..
                    } => Some((outcome, summary)),
                    _ => None,
                })
        {
            emit(
                &json!({"kind": "finish", "step": step, "act": scenario.current_act,
                         "outcome": outcome, "text": summary}),
            );
            return Ok(());
        }
        if let Some(id) = engine
            .storage
            .get_open_window(id)
            .await?
            .and_then(|w| w.scoreboard_message_id)
            && let Some(message) = chat
                .messages()
                .await?
                .into_iter()
                .find(|m| m["message_id"] == id)
            && let Some(button) = buttons(&message, CB_PREFIX_DETAILS).into_iter().next()
        {
            chat.click(1, &message, button).await?;
        }
    }
    Err("достигнут лимит игровых окон без финала".into())
}

async fn submit_turn(
    chat: &mut ChatPlayback,
    window: &ActionWindow,
    prompt: &Value,
    starter: bool,
    deadline: bool,
    step: u16,
) -> Result<()> {
    let players: Vec<_> = window
        .slots
        .iter()
        .filter(|(_, slot)| !matches!(slot, PlayerSlotState::Paused { .. }))
        .map(|(user, _)| user.0)
        .collect();
    let use_deadline = deadline && !(window.kind == WindowKind::Vote && players.len() == 1);
    for (index, &user) in players.iter().enumerate() {
        let leave_unconfirmed = use_deadline && index + 1 == players.len();
        if window.kind == WindowKind::Vote {
            let count = buttons(prompt, CB_PREFIX_VOTE).len();
            if !leave_unconfirmed
                && let Some(button) = buttons(prompt, CB_PREFIX_VOTE)
                    .into_iter()
                    .nth(index % count.max(1))
            {
                chat.click(user, prompt, button).await?;
            }
            continue;
        }
        if step > 1
            && index == 0
            && !leave_unconfirmed
            && let Some(button) = buttons(prompt, CB_PREFIX_SCENE_ACT).into_iter().next()
        {
            chat.click(user, prompt, button).await?;
            continue;
        }
        let mut reply = chat
            .reply(user, action(&window.scene_id, starter, index), prompt)
            .await?;
        if !leave_unconfirmed {
            let mut messages = chat.messages().await?;
            if find_button(&messages, CB_PREFIX_ROLL, Some(reply), 0).is_none() {
                reply = chat
                    .reply(
                        user,
                        "Проверяю ближайший проход и прикрываю товарищей.",
                        prompt,
                    )
                    .await?;
                messages = chat.messages().await?;
            }
            let (card, confirm) = find_button(&messages, CB_PREFIX_ROLL, Some(reply), 0)
                .ok_or("нет кнопки подтверждения заявки")?;
            chat.click(user, card, confirm).await?;
        }
    }
    if use_deadline || players.is_empty() {
        chat.advance_deadline(window).await?;
    } else {
        chat.wait_for_turn(window).await?;
    }
    Ok(())
}

fn action(scene: &str, starter: bool, player: usize) -> &'static str {
    if starter {
        match (scene, player) {
            ("tavern", 0) => {
                return "Расспрашиваю спорящих у камина о пропавших учениках и проверяю, кто торопится выйти из таверны.";
            }
            ("tavern", 1) => {
                return "Выбираю место у выхода и по следам на полу пытаюсь понять, кто только что выбежал под дождь.";
            }
            ("ambush", 0) => {
                return "Пробиваюсь через нишу и выбиваю оружие у ближайшего противника.";
            }
            ("negotiation", 0) => {
                return "Договариваюсь с дозорным о проводнике, чтобы добраться до чердака.";
            }
            ("finale", 0) => return "Набрасываюсь на хранителя у алтаря, чтобы прервать ритуал.",
            ("finale", 1) => {
                return "Подбираюсь к ученикам за спиной хранителя и пытаюсь вывести их с чердака.";
            }
            _ => {}
        }
    }
    [
        "Делаю шаг к цели отряда. Если кто-то мешает, пытаюсь обезвредить его и двигаюсь дальше.",
        "Осматриваю ближайший проход и укрытия в этой сцене, чтобы провести отряд в обход и подстраховать первого героя.",
        "Прикрываю товарищей и стараюсь сорвать ближайшую угрозу, пока мы продвигаемся к цели.",
    ][player]
}
