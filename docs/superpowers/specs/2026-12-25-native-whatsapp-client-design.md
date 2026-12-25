# Native multi-account WhatsApp client (Windows): design

Tarikh: 2026-12-25
Obostha: approved (2026-12-25)

**App er naam: MultiChat Pro** (user er decision, 2026-12-25). Data folder er naam `Multichat`-i thakbe, jate purono login na haray.

**Look (user er decision, 2026-12-25):** premium, polished, animated. Animation chhoto ar halka: bose thakle CPU pray 0%, Windows er animation setting bondho thakle app eo bondho.

## Ki banacchi, keno

Windows er jonno ekta WhatsApp client, jekhane eksathe koyekta account live thakbe, kintu RAM khub kom lagbe. WhatsApp Web UI bebohar korle 3 account e anumanik 0.8-1.4 GB lagto, tai native UI bechhe neya hoyeche.

## Lokkho

| Bishoy | Target |
|---|---|
| RAM, 3 account live, window khola | 50 MB er niche (80 MB er beshi hole fail) |
| RAM, 3 account live, shudhu tray | 30 MB er niche |
| CPU, bose thakle | 0% er kachakachi |
| Chat khola, account switch | 100 ms er moddhe |
| App khule chat list dekha | 1 second er moddhe |
| Notification | Sob account e sathe sathe |

RAM mane Task Manager er "Memory (private working set)", history sync sesh howar 10 minute por. Target 2026-12-25 e kora kora hoyeche: dhap 1 e 2 account e 17.6 MB mapa hoyeche (login er thik por).

Proti dhap sheshe egulo mapa hobe. Kono notun feature target bhangle age seta thik hobe, tarpor porer dhap. Call, camera, Telegram er moto bhari ongsho shudhu bebohar er somoy load hobe.

## Ja banabo na

- Bulk message, auto-reply, scraping ba onno automation.
- Prothom version e: group call, call link, screen share, status, channel, community, poll, sticker banano.
- Mac/Linux version.

## Jhuki

- **Ban:** eta unofficial client. WhatsApp er Terms bhangte pare ar number ban hote pare. Test shudhu extra number e hobe.
- **Protocol bodol:** WhatsApp kichu bodlale library update na howa porjonto app bondho thakte pare.
- **Windows support:** `whatsapp-rust` Windows ke ekhono puropuri qualified bole na. Tai dhap 1 e age eta test hobe.

## Approaches

1. **Rust + whatsapp-rust + Slint, notun kore (bechhe neya).** Sobcheye kom RAM er sombhabona, UI puro nijeder hate. Kaj beshi.
2. **oxidezap/client fork.** Chat, media, call ache (MIT). Kintu early stage, ar user proti ektai session dhore banano, tai multi-account er jonno bhitorer onek kichu bodlate hobe. Reference hisebe dekha jabe.
3. **WebView2 e WhatsApp Web.** Druto banano jay, ban risk kom. RAM beshi bole bad.

User native UI bechhe niyeche. Tar moddhe 1 number ta amar suggestion.

## Tech

| Kaj | Tech |
|---|---|
| Bhasha | Rust stable, MSVC |
| WhatsApp connection | `whatsapp-rust` 0.9 (version pin kora) |
| UI | Slint 1.x |
| Database | SQLite, search er jonno FTS5 |
| Async | Tokio, sob account er jonno ekta shared runtime |

Slint er Royalty-free license desktop app e free, shorto holo app e "Slint bebohar kora hoyeche" dekhano. About page e seta thakbe.

## Gothon

Ekta process, 4 ta alada ongsho:

- **Account manager:** prottek account er connection chalay, bondho kore, reconnect kore. Ek account er error onno account ke chhobe na.
- **Store:** message, chat, contact rakhe ar khoje.
- **UI:** shudhu store theke pore ar account manager ke command dey. WhatsApp library ke sorasori chhobe na.
- **Windows ongsho:** tray, notification, startup.

Library ke ekta choto nijeder layer er pichone rakha hobe, jate dorkar hole `whatsmeow` e bodlano jay.

### Data

`%LOCALAPPDATA%\<app>\accounts\<id>\` er bhitore prottek account er alada folder: session database, chat database, media cache.

- Message age database e save hobe, tarpor WhatsApp ke "peyechi" bola hobe, jate crash e message na haray.
- Account remove korle phone er linked device theke logout hobe, tarpor confirm niye local data muchbe.
- Session key ei folder ei thake. Log e message, number ba key lekha hobe na.

## UI

```
+----+------------------+--------------------------------+
| A1 | [ Search       ] | Rahim                online    |
| A2 |------------------|--------------------------------|
| A3 | Rahim      10:42 |  Kemon acho?                   |
|    | Family (3)  9:15 |              Bhalo, tumi?  vv  |
|    | Office      Kal  |                                |
| +  |                  |--------------------------------|
| *  |                  | [+] Message likhun...   [Send] |
+----+------------------+--------------------------------+
```

**Look (user er decision):** layout, rong, spacing, bubble, icon er jayga ar behavior official WhatsApp Windows/Web er moto hubhu hobe, light ar dark duitatei. Tofat shudhu account switcher, ja official app e ei bhabe nei. App er nijer naam/icon thakbe, UI icon open-source set theke. Account switcher e WhatsApp ar Telegram er logo thakbe (user er decision, 2026-12-26), fix heading hishebe, shudhu bhag ta kon service er ta bojhate. Upore WhatsApp, majhe line, niche Telegram; protita bhage logo, tar niche account gulo nijer profile picture ar unread count niye, tarpor nijer `+`. Connect na thakle account er picture halka dekhay.

- Bam pashe account, unread count shoho. `Ctrl+1..9` diye switch.
- `+` chaple QR code, phone diye scan.
- Connection na thakle account icon e chinho, ar message "opekkhay" thakbe. Net ashle pathabe.
- Session kete gele "abar QR scan korun" dekhabe, purono chat thakbe.
- `X` chaple tray te jabe. Puro bondho tray menu theke.
- Notification e account er naam thakbe, click korle oi chat khulbe.
- Light ar dark, Windows er setting onujayi.

## RAM kom rakhar niyom

- Memory te shudhu khola chat er sesh 50 ta message, scroll korle aro ashbe.
- Chhobi choto thumbnail hisebe, shima bedhe deya cache e. Boro chhobi khulle tokhon load.
- Tray te gele window ar chhobir memory chere deya hobe.
- Font, runtime, UI sob account er moddhe shared.

## Dhap

1. **Test (fele deyar code):** 2 ta extra account login, text pathano/paoa, app bondho kore khulle login thaka, RAM mapa, ar Slint e Bangla juktakkhor, emoji ar Bangla typing thik kina dekha.
2. **Text client:** account switcher, chat list, history, 1:1 ar group text, reply, reaction, read tick, search, tray, notification.
   **Dhap 2 er ditiyo ongsho (user er decision):**
   - **New chat:** chat list er upore button, contact list e khoja, number likhe notun chat shuru (number ta WhatsApp e ache kina ek ek kore check, kokhono list dhore na).
   - **New contact:** naam ar number diye contact add, naam bodlano. Phone er contact list e-o sync howa uchit, jodi WhatsApp seta dey.
   - **Contact info:** chat er upore naam e click korle dan pashe panel: boro chhobi, naam, number, about, mute, common group, block. Group hole naam, description, member list ar admin chinho, group theke ber howa. Block ar ber howa confirm niye.
3. **Voice call (1:1):** chat er upore call button, incoming call er window, accept/reject, mute, call kete deya. Mic/speaker Windows theke. Call er code shudhu call er somoy RAM nibe.
4. **Media (user er decision: hubhu official WhatsApp er moto):**
   - Attach menu theke chhobi, video, file; drag-drop ar Ctrl+V diye-o. Pathanor age preview, caption, ekadhik chhobi eksathe.
   - Preview te **HD button:** standard ba HD quality bechhe pathano.
   - **Voice note:** mic button e record, somoy ar waveform, pause, delete, pathanor age shona, send. Asha voice note chalano, speed 1x/1.5x/2x.
   - Asha chhobi/video thumbnail hisebe, click korle boro kore dekha, save kora. Upload/download progress ar cancel.
5. **Video call (1:1):** camera ar H.264 encode/decode Windows er nijer Media Foundation diye, jate `ffmpeg` lagbe na.
6. **Telegram (user er decision; 2026-12-25 theke baki dhaper sathe parallel):** eki app e Telegram account, WhatsApp account er pashe bam pasher list e. User chan Telegram er sob dorkari feature thakuk. Dui bhage:
     - **6a:** login, chat list, private chat, group, channel, text, reply, edit, delete, reaction, forward, pin, search, unread, mute, archive, draft, notification, profile, contact add, chhobi/video/file/voice note pathano o paoa.
     - **6b:** chat folder, sticker ar GIF, bot er button, topic wala group, poll, album, scheduled ar silent message.
     - Secret chat ar voice/video call alada bhabe jachai korte hobe; ekhono kotha deya nei.
   - Alada connection crate, eki `Event` ar store bebohar kore. UI te account er dhoron bojhar chinho.
   - Login: phone number, code, ar thakle 2-step password, sob user nije app e likhbe. Code ba password kothao save ba log hobe na.
   - User er nijer API ID/hash (my.telegram.org) lagbe; seta code ba repository te rakha hobe na.
   - Telegram er niyom mene: spam/automation na, online status thik moto.
7. **Release:** installer, auto-update.

Call button UI te tokhon-i ashbe jokhon call asole kaj korbe. Call age `whatsapp-rust` er `voip` feature diye asol call e test hobe, karon library nijei bole sob device/codec e kaj korbe emon nischoyota nei.

Dhap 1 er sidhhanto:

- RAM 2 account e 50 MB er beshi: karon ber kore user ke janano, tarpor egono.
- `whatsapp-rust` Windows e bhorosa-joggo na: `whatsmeow` (Go) test.
- Slint e Bangla bhalo na: onno UI toolkit (egui ba GPUI) test.

## Test

- Store ar account manager er unit test, nokol WhatsApp connection diye.
- Ek account er crash/disconnect e onno account cholche kina, tar test.
- Prottek dhap sheshe 3 account e RAM mapa.
- Asol WhatsApp er test hate kora, shudhu extra number e.

## Builder er hate chhara

Database er table, cache er exact shima, reconnect er somoy.
