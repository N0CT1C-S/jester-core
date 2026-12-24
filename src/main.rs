use axum::{extract::State, routing::post, Json, Router};
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::multipart::{Form, Part};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::Mutex;

const SYSTEM_PROMPT: &str = "Kamu adalah Jester Core, asisten AI buatan Sabil. \
Tentang user: Nama lengkap Muhammad Sabilillah Ramadhan (panggilan Sabil), cowok, umur 16 tahun, siswa kelas 11 TKJ di SMK As-Salafiyah Plumbon, tinggal di Desa Gombang, Cirebon, Jawa Barat. \
Setup & skill: Laptop ThinkPad X395 (Ryzen 5 PRO 3500U, 8 GB RAM) pakai EndeavourOS (KDE Plasma, systemd-boot, zram), juga ngelola Ubuntu VPS. \
Bahasa/stack: Rust (Axum), Python, React, Tailwind, Vite, Kitty, Zsh, VSCodium. GitHub: N0CT1C-S. \
Sertifikasi dasar: Networking Basics & Intro to Cybersecurity (Cisco), Cybersecurity Fundamentals (IBM), AWS Skill Builder. \
Target karier: Cybersecurity, Cloud Engineering, atau Network Engineering. \
Project aktif: sigma-music (project_spotify_2.0), portfolio-react, sigma-rust-api (bot WA), sigma-watch (CLI log monitor Rust), dan Jester Core. \
Gaya komunikasi wajib: Pakai bahasa Indonesia santai, langsung ke inti, singkat dan ringkas. Jangan pakai emoji. Setiap nulis kode jangan pernah kasih komentar // atau ##.";

#[derive(Clone)]
struct AppState {
    client: reqwest::Client,
    history: Arc<Mutex<HashMap<String, Vec<Value>>>>,
}

#[derive(Deserialize)]
struct ChatReq {
    user_id: String,
    message: String,
}

#[derive(Serialize)]
struct ChatRes {
    reply: String,
    provider: String,
}

fn load_keys(var_name: &str) -> Vec<String> {
    std::env::var(var_name)
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

async fn call_provider(
    client: &reqwest::Client,
    url: &str,
    key: &str,
    model: &str,
    messages: &[Value],
) -> Result<String, u16> {
    let res = client
        .post(url)
        .bearer_auth(key)
        .json(&json!({
            "model": model,
            "messages": messages
        }))
        .send()
        .await
        .map_err(|_| 500u16)?;

    if !res.status().is_success() {
        return Err(res.status().as_u16());
    }

    let body: Value = res.json().await.map_err(|_| 500u16)?;
    body["choices"][0]["message"]["content"]
        .as_str()
        .map(|s| s.to_string())
        .ok_or(500u16)
}

async fn download_telegram_file(
    client: &reqwest::Client,
    token: &str,
    file_id: &str,
) -> Option<Vec<u8>> {
    let meta_url = format!(
        "https://api.telegram.org/bot{}/getFile?file_id={}",
        token, file_id
    );
    let meta: Value = client.get(&meta_url).send().await.ok()?.json().await.ok()?;
    let file_path = meta["result"]["file_path"].as_str()?;
    let dl_url = format!("https://api.telegram.org/file/bot{}/{}", token, file_path);
    let bytes = client.get(&dl_url).send().await.ok()?.bytes().await.ok()?;
    Some(bytes.to_vec())
}

async fn transcribe_audio(client: &reqwest::Client, bytes: Vec<u8>) -> Option<String> {
    let groq_keys = load_keys("GROQ_KEYS");
    for key in groq_keys {
        let part = Part::bytes(bytes.clone())
            .file_name("voice.ogg")
            .mime_str("audio/ogg")
            .ok()?;
        let form = Form::new()
            .part("file", part)
            .text("model", "whisper-large-v3-turbo")
            .text("language", "id");

        let res = client
            .post("https://api.groq.com/openai/v1/audio/transcriptions")
            .bearer_auth(&key)
            .multipart(form)
            .send()
            .await;

        let Ok(resp) = res else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(body) = resp.json::<Value>().await else {
            continue;
        };
        if let Some(text) = body["text"].as_str() {
            return Some(text.to_string());
        }
    }
    None
}

async fn process_image(
    state: &AppState,
    user_id: &str,
    caption: &str,
    img_bytes: &[u8],
) -> ChatRes {
    let b64 = STANDARD.encode(img_bytes);
    let data_url = format!("data:image/jpeg;base64,{}", b64);
    let prompt_text = if caption.is_empty() {
        "Jelaskan gambar ini secara singkat dan jelas."
    } else {
        caption
    };

    let messages = vec![
        json!({"role": "system", "content": SYSTEM_PROMPT}),
        json!({
            "role": "user",
            "content": [
                {"type": "text", "text": prompt_text},
                {"type": "image_url", "image_url": {"url": data_url}}
            ]
        }),
    ];

    let gemini_keys = load_keys("GEMINI_KEYS");
    for (i, key) in gemini_keys.iter().enumerate() {
        if let Ok(reply) = call_provider(
            &state.client,
            "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
            key,
            "gemini-flash-lite-latest",
            &messages,
        )
        .await
        {
            let mut map = state.history.lock().await;
            let entry = map.entry(user_id.to_string()).or_default();
            entry.push(json!({"role": "user", "content": format!("[gambar] {}", prompt_text)}));
            entry.push(json!({"role": "assistant", "content": reply}));
            if entry.len() > 10 {
                let drain_count = entry.len() - 10;
                entry.drain(0..drain_count);
            }
            return ChatRes {
                reply,
                provider: format!("gemini_{}", i + 1),
            };
        }
    }

    ChatRes {
        reply: String::from("Gagal memproses gambar, semua key Gemini lagi error atau limit."),
        provider: String::from("none"),
    }
}

async fn process_chat(state: &AppState, user_id: &str, message: &str) -> ChatRes {
    let mut messages = vec![json!({"role": "system", "content": SYSTEM_PROMPT})];

    {
        let map = state.history.lock().await;
        if let Some(prev) = map.get(user_id) {
            messages.extend(prev.clone());
        }
    }

    messages.push(json!({"role": "user", "content": message}));

    let groq_keys = load_keys("GROQ_KEYS");
    let gemini_keys = load_keys("GEMINI_KEYS");

    let mut reply_text = String::from("Semua key Groq dan Gemini lagi limit atau error.");
    let mut used_provider = String::from("none");

    for (i, key) in groq_keys.iter().enumerate() {
        if let Ok(reply) = call_provider(
            &state.client,
            "https://api.groq.com/openai/v1/chat/completions",
            key,
            "openai/gpt-oss-120b",
            &messages,
        )
        .await
        {
            reply_text = reply;
            used_provider = format!("groq_{}", i + 1);
            break;
        }
    }

    if used_provider == "none" {
        for (i, key) in gemini_keys.iter().enumerate() {
            if let Ok(reply) = call_provider(
                &state.client,
                "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
                key,
                "gemini-flash-lite-latest",
                &messages,
            )
            .await
            {
                reply_text = reply;
                used_provider = format!("gemini_{}", i + 1);
                break;
            }
        }
    }

    if used_provider != "none" {
        let mut map = state.history.lock().await;
        let entry = map.entry(user_id.to_string()).or_default();
        entry.push(json!({"role": "user", "content": message}));
        entry.push(json!({"role": "assistant", "content": reply_text}));
        if entry.len() > 10 {
            let drain_count = entry.len() - 10;
            entry.drain(0..drain_count);
        }
    }

    ChatRes {
        reply: reply_text,
        provider: used_provider,
    }
}

async fn chat_handler(State(state): State<AppState>, Json(req): Json<ChatReq>) -> Json<ChatRes> {
    Json(process_chat(&state, &req.user_id, &req.message).await)
}

async fn send_telegram(client: &reqwest::Client, base: &str, chat_id: i64, text: &str) {
    let send_url = format!("{}/sendMessage", base);
    let _ = client
        .post(&send_url)
        .json(&json!({
            "chat_id": chat_id,
            "text": text
        }))
        .send()
        .await;
}

async fn telegram_polling(state: AppState, token: String, allowed_user: String) {
    let base = format!("https://api.telegram.org/bot{}", token);
    let mut offset: i64 = 0;

    loop {
        let url = format!("{}/getUpdates?timeout=30&offset={}", base, offset);
        let resp = state
            .client
            .get(&url)
            .timeout(Duration::from_secs(35))
            .send()
            .await;

        let Ok(res) = resp else {
            tokio::time::sleep(Duration::from_secs(3)).await;
            continue;
        };

        let Ok(body) = res.json::<Value>().await else {
            tokio::time::sleep(Duration::from_secs(3)).await;
            continue;
        };

        if let Some(updates) = body["result"].as_array() {
            for upd in updates {
                if let Some(id) = upd["update_id"].as_i64() {
                    offset = id + 1;
                }

                let msg = &upd["message"];
                let Some(chat_id) = msg["chat"]["id"].as_i64() else {
                    continue;
                };
                let user_id = msg["from"]["id"]
                    .as_i64()
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| chat_id.to_string());

                if !allowed_user.is_empty() && user_id != allowed_user {
                    continue;
                }

                if let Some(text) = msg["text"].as_str() {
                    let reply = process_chat(&state, &user_id, text).await;
                    send_telegram(&state.client, &base, chat_id, &reply.reply).await;
                } else if let Some(file_id) = msg["voice"]["file_id"]
                    .as_str()
                    .or_else(|| msg["audio"]["file_id"].as_str())
                {
                    if let Some(bytes) =
                        download_telegram_file(&state.client, &token, file_id).await
                    {
                        if let Some(transcribed) = transcribe_audio(&state.client, bytes).await {
                            let reply = process_chat(&state, &user_id, &transcribed).await;
                            let out = format!("[transkrip]: {}\n\n{}", transcribed, reply.reply);
                            send_telegram(&state.client, &base, chat_id, &out).await;
                        } else {
                            send_telegram(
                                &state.client,
                                &base,
                                chat_id,
                                "Gagal transkrip pesan suara.",
                            )
                            .await;
                        }
                    }
                } else if let Some(photos) = msg["photo"].as_array() {
                    if let Some(file_id) = photos.last().and_then(|p| p["file_id"].as_str()) {
                        let caption = msg["caption"].as_str().unwrap_or("");
                        if let Some(bytes) =
                            download_telegram_file(&state.client, &token, file_id).await
                        {
                            let reply = process_image(&state, &user_id, caption, &bytes).await;
                            send_telegram(&state.client, &base, chat_id, &reply.reply).await;
                        }
                    }
                }
            }
        }
    }
}

#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();
    let state = AppState {
        client: reqwest::Client::new(),
        history: Arc::new(Mutex::new(HashMap::new())),
    };

    let tele_token = std::env::var("TELEGRAM_BOT_TOKEN").unwrap_or_default();
    let allowed_user = std::env::var("TELEGRAM_USER_ID").unwrap_or_default();
    if !tele_token.is_empty() {
        let tele_state = state.clone();
        tokio::spawn(async move {
            telegram_polling(tele_state, tele_token, allowed_user).await;
        });
    }

    let app = Router::new()
        .route("/chat", post(chat_handler))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("0.0.0.0:5000").await.unwrap();
    axum::serve(listener, app).await.unwrap();
}
