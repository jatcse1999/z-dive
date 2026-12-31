<img src="assets/logo.png" width="72" alt="Zdive logo">

# Zdive

Tell your Windows PC what to do, by voice or text, and watch it happen. Zdive opens apps, clicks, types and searches for you, using the AI account you already have.

![Zdive home screen](docs/home.png)

## What it does

- **Works in your apps.** "Open Notepad and write a shopping list" opens Notepad and types the list.
- **Takes corrections.** Speak again while it works and it changes the same task. Press **Esc** to stop.
- **Uses your account.** Sign in with ChatGPT (Codex), Claude Code, Antigravity, Cursor, OpenCode, Grok, Kiro or Pi, or add an OpenAI, Anthropic or Gemini API key. Your provider's limits and charges apply.
- **Speaks your language.** The app comes in English, বাংলা, हिन्दी and Español. You can add another language with one JSON file.
- **Listens on your PC.** Speech is turned into text locally by [tinyasr](https://github.com/dkaraush/tinyasr). 75 languages, including Bangla and Hindi, in packs of 30 to 40 MB. Add several and Zdive can detect which one you speak.
- **Types for you.** Press **Alt+Shift+D** and speak. Your words are typed into the app you are using, with no AI account involved.
- **Remembers your tasks.** Save a task to the home screen, run it again with one click, and find finished tasks in History after a restart.

| | |
| --- | --- |
| ![Steps of a task](docs/thread.png) | ![Bangla interface](docs/home-bangla.png) |
| ![Language settings](docs/language.png) | ![Splash screen](docs/splash.png) |

## Install

1. Get `Zdive-Setup.exe` from the Releases page, or build it yourself as shown below.
2. Run it. The installer is unsigned, so Windows may show a warning.
3. Choose your language, install voice if you want it, and sign in to one AI provider.
4. Press **Alt+Shift+Space** and speak, or type a task.

Zdive installs to `%LOCALAPPDATA%\Programs\Zdive`. Settings are in `%APPDATA%\Zdive-Computer`.

## Privacy

Zdive sends your command, screen text and sometimes screenshots to the AI provider you choose. Close banking, password and private pages before you start a task. API keys are stored in your local settings file. History is a file beside it; you can clear it or turn it off on the History page.

## Add an app language

1. Open **Settings → Language → Create template**. The language folder opens with `template.json`.
2. Set `code` and `name`, then translate the lines under `strings`. Lines left empty stay in English.
3. Save the file as your language code, for example `fr.json`, and press **Reload**.

To include a language in the app, add its file to `assets/lang` and to the list in `crates/zdive-app/src/i18n.rs`.

## Build

You need Rust with the MSVC toolchain and the Windows SDK.

```powershell
cargo test --locked --workspace
.\scripts\package.ps1   # creates target\release\Zdive-Setup.exe
```

To publish a version, raise the number in `Cargo.toml` and run **Actions → Publish Zdive for Windows**. Copies installed from that release update from this repository. Local builds never update themselves.

## Author

Zdive edition by **Jobayet Ahmmed**, e-Commerce Automation Engineer: [Facebook](https://www.facebook.com/jobayettushar99/) · [LinkedIn](https://www.linkedin.com/in/jobayettushar/) · [GitHub](https://github.com/jatcse1999/) · [WhatsApp](https://wa.me/8801300846741)

