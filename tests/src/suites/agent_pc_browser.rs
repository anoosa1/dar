//! Agents on the user's PCs in a real browser: connecting one, a whole thread, and a phone.

use super::agent_git_support::sign_in_at;
use super::agent_pc_support::{Pc, repository};
use dar_acceptance::browser::{ContextOptions, State, contains, regex};
use dar_acceptance::prelude::*;
use dar_acceptance::ui;
use std::fs;

pub const SUITE: Suite = Suite {
    name: "agent-pc-browser",
    cases: &[
        case!(a_pc_from_its_code_to_a_commit),
        case!(a_thread_is_searched_edited_and_forked),
        case!(agents_and_automations_are_seen),
        case!(agents_show_pages_and_files),
        case!(a_web_page_on_the_pc_is_used),
        case!(a_phone_can_do_it_too),
        case!(a_repository_in_dar_becomes_a_project),
    ],
};

/// What the page looks like in both themes; nothing may be wider than the page.
async fn look(t: &Ctx, page: &Page, name: &str) -> Result<()> {
    for theme in ["dark", "light"] {
        page.emulate_media(Some(theme), None, None).await?;
        let still = "() => document.getAnimations().every(a => !(a instanceof CSSTransition))";
        page.wait_for_function(still).await?;
        page.screenshot(t.screenshot(&format!("agent-pc-{name}-{theme}.png")), false)
            .await?;
    }
    let wide = "() => document.documentElement.scrollWidth > innerWidth";
    ensure!(
        page.evaluate(wide).await? == json!(false),
        "{name} is wider than the page"
    );
    Ok(())
}

/// Opens the address the PC shows, gives the password and a name, and adds `work` as a project.
async fn connect(t: &Ctx, page: &Page, base: &str, pc: &mut Pc, name: &str) -> Result<()> {
    sign_in_at(page, base, "admin", PASSWORD).await?;
    ui::signed_in(page).await?;
    let (mut child, code) = pc.begin(base)?;
    page.goto(&format!("{base}/agent?connect={code}")).await?;
    let connect = page.get_by_role("dialog", "Connect a PC");
    let shown = format!("{}-{}", &code[..4], &code[4..]);
    connect
        .get_by_text(contains(shown.as_str()))
        .wait_for()
        .await?;
    ensure!(
        !page.url().contains("connect="),
        "the code stays in the address"
    );
    connect.get_by_label("Name").fill("Desk").await?;
    look(t, page, &format!("{name}-connect")).await?;
    connect.get_by_role("button", "Connect").click().await?;
    // Nothing reaches a PC before the password.
    let sheet = page.get_by_role("dialog", "Work on your PCs");
    sheet
        .get_by_label("Password")
        .fill("wrong password")
        .await?;
    sheet.get_by_role("button", "Continue").click().await?;
    sheet
        .get_by_text("This password is not right.")
        .wait_for()
        .await?;
    look(t, page, &format!("{name}-password")).await?;
    sheet.get_by_label("Password").fill(PASSWORD).await?;
    sheet.get_by_role("button", "Continue").click().await?;
    let done = tokio::task::spawn_blocking(move || child.wait()).await??;
    ensure!(done.success(), "dar-runner connect failed");
    pc.start()?;

    let editor = page.locator("[data-editor-pane]");
    let source = editor.get_by_role("combobox", "Project source");
    ui::choose(&source, ui::Choice::Value("pc")).await?;
    editor.get_by_role("button", regex("^work")).click().await?;
    editor.get_by_text("Selected: work").wait_for().await?;
    look(t, page, &format!("{name}-folder")).await?;
    editor.get_by_role("button", "Add project").click().await?;
    page.get_by_text("On Desk").wait_for().await?;
    // Until now it may be the project of another case. The field moves up when the rest comes.
    page.get_by_text(pc.work.display().to_string().as_str())
        .wait_for()
        .await?;
    page.get_by_text("Fixture").first().wait_for().await?;
    page.get_by_text("This folder").first().wait_for().await?;
    Ok(())
}

async fn send(page: &Page, text: &str) -> Result<()> {
    page.get_by_label("Message").fill(text).await?;
    page.get_by_role("button", regex("^(Send|Queue)"))
        .last()
        .click()
        .await
}

/// Waits until `n` turns ended.
async fn turns(page: &Page, n: usize) -> Result<()> {
    page.wait_for_function_with(
        "n => document.querySelectorAll('.pc-turn').length >= n && !document.querySelector('.pc-progress')?.textContent",
        json!(n),
    )
    .await?;
    Ok(())
}

async fn a_pc_from_its_code_to_a_commit(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let browser = Browser::shared().await?;
    let context = browser.new_context_sized(1440, 900).await?;
    let page = context.new_page().await?;
    let errors = page.collect_errors(|m| m.contains("Failed to load resource"));
    let mut pc = Pc::new(t)?;
    connect(t, &page, &instance.base, &mut pc, "desktop").await?;

    // A new thread: the default lets the agent work freely in the folder.
    page.get_by_role("button", "Permissions: Auto in workspace")
        .wait_for()
        .await?;
    look(t, &page, "desktop-new").await?;
    send(&page, "work please").await?;
    page.get_by_text("I look at the project first.")
        .wait_for()
        .await?;
    turns(&page, 1).await?;
    page.get_by_text(contains("Done."))
        .first()
        .wait_for()
        .await?;
    look(t, &page, "desktop-turn").await?;
    page.locator(".agent-work-toggle").last().click().await?;
    page.get_by_role("button", contains("grep two"))
        .click()
        .await?;
    page.locator(".agent-step")
        .get_by_role("button", contains("Edited"))
        .click()
        .await?;
    page.locator(".pc-diff")
        .get_by_text("two")
        .first()
        .wait_for()
        .await?;
    look(t, &page, "desktop-steps").await?;

    // An approval above the message field.
    send(&page, "ask me").await?;
    let card = page.get_by_role("form", "Approval");
    card.get_by_text("touch run.txt").wait_for().await?;
    page.locator(".agent-thread-list")
        .get_by_text("Needs you")
        .wait_for()
        .await?;
    look(t, &page, "desktop-approval").await?;
    card.get_by_role("button", "Allow").click().await?;
    turns(&page, 2).await?;
    ensure!(pc.work.join("run.txt").exists());
    ensure!(card.count().await? == 0);

    // A question.
    send(&page, "question for me").await?;
    let card = page.get_by_role("form", "Question");
    card.get_by_text("B").first().click().await?;
    look(t, &page, "desktop-question").await?;
    card.get_by_role("button", "Send answer").click().await?;
    turns(&page, 3).await?;
    page.get_by_text(contains("You chose")).wait_for().await?;

    // A page that comes back in the middle of a turn sees the rest; a message can wait.
    send(&page, "wait for it").await?;
    page.get_by_text("Waiting for you.").wait_for().await?;
    page.reload().await?;
    page.get_by_text("Waiting for you.").wait_for().await?;
    page.get_by_label("Message").fill("where are you").await?;
    page.get_by_role("button", "Queue").click().await?;
    page.get_by_role("group", "Queued messages")
        .get_by_text("where are you")
        .wait_for()
        .await?;
    look(t, &page, "desktop-queue").await?;
    page.get_by_role("button", "Stop").click().await?;
    turns(&page, 4).await?;
    page.get_by_text(contains("last turn did not finish"))
        .wait_for()
        .await?;
    page.get_by_role("button", "Continue").click().await?;
    turns(&page, 5).await?;
    page.get_by_text(contains("/work"))
        .last()
        .wait_for()
        .await?;

    // What changed, and Git.
    page.locator(".pc-turn")
        .first()
        .get_by_role("button", "Review")
        .click()
        .await?;
    let review = page.get_by_role("complementary", "Changes");
    review
        .get_by_role("region", "read.me")
        .first()
        .wait_for()
        .await?;
    look(t, &page, "desktop-review").await?;
    review
        .get_by_role("button", contains("Changes to show"))
        .click()
        .await?;
    page.get_by_role("menuitemradio", contains("Uncommitted"))
        .click()
        .await?;
    review
        .get_by_role("region", "run.txt")
        .first()
        .wait_for()
        .await?;
    review.get_by_role("button", "Commit").click().await?;
    review
        .get_by_label("What changed")
        .fill("Second line")
        .await?;
    look(t, &page, "desktop-commit").await?;
    review
        .get_by_role("form", "Commit")
        .get_by_role("button", "Commit")
        .click()
        .await?;
    review.get_by_text("Committed.").wait_for().await?;
    review.get_by_text("No changes").wait_for().await?;
    assert_eq!(pc.git(&["log", "-1", "--format=%s"])?, "Second line");

    // Undo what the first turn did.
    let turn = page.locator(".pc-turn").first();
    turn.get_by_role("button", "Undo").click().await?;
    turn.get_by_role("button", "Undo turn").click().await?;
    turn.get_by_text("Undone.").wait_for().await?;
    assert_eq!(fs::read_to_string(pc.work.join("read.me"))?, "one\n");

    // The terminal is the PC's own shell in the thread's folder.
    page.get_by_role("button", "Toggle command output")
        .click()
        .await?;
    let terminal = page.locator(".agent-terminal");
    terminal.wait_for_state(State::Visible).await?;
    terminal
        .get_by_role("button", "Open terminal")
        .click()
        .await?;
    terminal
        .get_by_text("Your shell on Desk")
        .wait_for()
        .await?;
    let shell = terminal.get_by_role("log", "Terminal");
    shell.press_sequentially("echo $((6*7))-here").await?;
    shell.press("Enter").await?;
    shell
        .get_by_text(contains("42-here"))
        .first()
        .wait_for()
        .await?;
    look(t, &page, "desktop-terminal").await?;
    page.get_by_role("button", "Close command output")
        .click()
        .await?;

    // Files and settings.
    review.get_by_role("tab", "Files").click().await?;
    review.get_by_text("read.me").first().wait_for().await?;
    look(t, &page, "desktop-files").await?;
    page.get_by_role("button", "Close changes").click().await?;
    page.get_by_role("button", "PCs").click().await?;
    let settings = page.get_by_role("dialog", "Agent settings");
    settings
        .get_by_role("region", "Desk")
        .get_by_text("Online")
        .wait_for()
        .await?;
    look(t, &page, "desktop-pcs").await?;
    settings
        .get_by_role("button", "Close")
        .last()
        .click()
        .await?;

    // Off: the message waits for the PC.
    pc.stop();
    page.get_by_text(contains("Desk is offline."))
        .wait_for()
        .await?;
    send(&page, "Are you there").await?;
    page.get_by_text("Waiting for Desk").wait_for().await?;
    // The page goes to what was sent, although it showed the first turn.
    let shown = "() => [...document.querySelectorAll('.agent-message-user')].at(-1).getBoundingClientRect().bottom < innerHeight";
    page.wait_for_function(shown).await?;
    look(t, &page, "desktop-offline").await?;
    pc.start()?;
    turns(&page, 6).await?;
    page.get_by_text("Are you there").last().wait_for().await?;

    let errors = errors.lock().unwrap().clone();
    ensure!(errors.is_empty(), "errors on the page: {errors:?}");
    context.close().await?;
    Ok(())
}

async fn a_thread_is_searched_edited_and_forked(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let browser = Browser::shared().await?;
    let context = browser.new_context_sized(1440, 900).await?;
    let page = context.new_page().await?;
    let errors = page.collect_errors(|m| m.contains("Failed to load resource"));
    let mut pc = Pc::new(t)?;
    connect(t, &page, &instance.base, &mut pc, "again").await?;
    send(&page, "What is this project about").await?;
    turns(&page, 1).await?;
    send(&page, "edit something").await?;
    turns(&page, 2).await?;
    ensure!(pc.work.join("made.txt").exists());

    // A side chat, while the thread stays as it is.
    page.get_by_role("button", "Open surface").click().await?;
    page.get_by_role("menuitem", "Side chat").click().await?;
    let side = page.locator(".pc-side");
    side.get_by_role("button", "Start a side chat")
        .click()
        .await?;
    side.get_by_label("Message").fill("where is it").await?;
    side.get_by_role("button", "Send").click().await?;
    side.locator(".pc-turn").wait_for().await?;
    side.get_by_text(contains("/work"))
        .last()
        .wait_for()
        .await?;
    look(t, &page, "desktop-side").await?;
    ensure!(page.locator(".agent-center .pc-turn").count().await? == 2);
    // The list shows only the thread it belongs to.
    let list = page.locator(".agent-thread-list");
    ensure!(list.get_by_text("where is it").count().await? == 0);

    // Find.
    let main = page.locator(".agent-center");
    page.get_by_role("button", "Thread actions").click().await?;
    page.get_by_role("menuitem", "Find in thread")
        .click()
        .await?;
    page.get_by_label("Find in thread").fill("about").await?;
    page.get_by_text("2 / 2").wait_for().await?;
    main.locator("[data-match]").wait_for().await?;
    look(t, &page, "desktop-find").await?;
    page.get_by_role("button", "Close find").click().await?;

    // Edit the second message, and take back what it did.
    let second = main.locator(".agent-message-user").last();
    second.get_by_role("button", "Edit message").click().await?;
    let form = page.get_by_role("form", "Edit message");
    form.get_by_label("Message").fill("only talk").await?;
    form.get_by_text(contains("Also put the files back"))
        .click()
        .await?;
    look(t, &page, "desktop-edit").await?;
    form.get_by_role("button", "Send").click().await?;
    main.get_by_text("only talk").first().wait_for().await?;
    turns(&page, 2).await?;
    ensure!(!pc.work.join("made.txt").exists());
    ensure!(main.get_by_text("edit something").count().await? == 0);

    // Go on from the first answer in another thread.
    main.locator(".pc-turn")
        .first()
        .get_by_role("button", "Fork from here")
        .click()
        .await?;
    page.get_by_role("heading", contains("Fork: "))
        .wait_for()
        .await?;
    main.get_by_text("What is this project about")
        .first()
        .wait_for()
        .await?;
    ensure!(main.get_by_text("only talk").count().await? == 0);
    keys(&page).await?;
    let errors = errors.lock().unwrap().clone();
    ensure!(errors.is_empty(), "errors on the page: {errors:?}");
    context.close().await?;
    Ok(())
}

/// What the keyboard does in a thread that has one turn.
async fn keys(page: &Page) -> Result<()> {
    // Typed with nothing in use: it goes to the message.
    let field = page.get_by_label("Message");
    let leave = "() => document.activeElement.blur()";
    page.evaluate(leave).await?;
    page.keyboard().press("w").await?;
    page.keyboard().press("a").await?;
    field.press("End").await?;
    ensure!(field.input_value().await? == "wa", "typing does not reach");
    field.fill("").await?;

    // A long text becomes a file, wherever it is pasted.
    page.evaluate(leave).await?;
    page.evaluate(
        "() => { const d = new DataTransfer(); d.setData('text/plain', 'line\\n'.repeat(8000)); \
         document.body.dispatchEvent(new ClipboardEvent('paste', { clipboardData: d, bubbles: true, cancelable: true })); }",
    )
    .await?;
    page.get_by_role("button", "Remove pasted-text.txt")
        .click()
        .await?;

    // The last message that waits comes back, and Escape stops the turn.
    send(page, "wait").await?;
    page.get_by_text("Waiting for you.").wait_for().await?;
    field.fill("later").await?;
    page.get_by_role("button", "Queue").click().await?;
    let waiting = page.get_by_role("group", "Queued messages");
    waiting.get_by_text("later").wait_for().await?;
    let sent = "() => { const f = document.activeElement; return f?.tagName === 'TEXTAREA' && !f.disabled && !f.value; }";
    page.wait_for_function(sent).await?;
    field.press("Alt+ArrowUp").await?;
    waiting.wait_for_state(State::Hidden).await?;
    ensure!(field.input_value().await? == "later", "nothing came back");
    field.fill("").await?;
    field.press("Escape").await?;
    turns(page, 2).await?;

    // The next thread in the list, or the one before, and the way back.
    let open = "() => document.querySelector('.agent-thread-select[aria-current]')?.title";
    let changed = "t => { const now = document.querySelector('.agent-thread-select[aria-current]')?.title; return now && now !== t; }";
    let first = page.evaluate(open).await?;
    let at_top = page
        .evaluate(
            "() => document.querySelector('.agent-thread-select').hasAttribute('aria-current')",
        )
        .await?;
    let (there, back) = if at_top == true {
        ("]", "[")
    } else {
        ("[", "]")
    };
    page.keyboard()
        .press(&format!("Control+Shift+{there}"))
        .await?;
    page.wait_for_function_with(changed, first.clone()).await?;
    let second = page.evaluate(open).await?;
    page.keyboard()
        .press(&format!("Control+Shift+{back}"))
        .await?;
    page.wait_for_function_with(changed, second).await?;
    ensure!(page.evaluate(open).await? == first, "not back");
    Ok(())
}

async fn agents_and_automations_are_seen(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let browser = Browser::shared().await?;
    let context = browser.new_context_sized(1440, 900).await?;
    let page = context.new_page().await?;
    let mut pc = Pc::new(t)?;
    connect(t, &page, &instance.base, &mut pc, "agents").await?;

    // An agent starts another one: seen where it was started, and heard when it ends.
    send(
        &page,
        r#"use delegate_task {"task":"where are you","title":"Find the folder"}"#,
    )
    .await?;
    turns(&page, 2).await?;
    let told = page.locator(".pc-told");
    told.get_by_text(contains("has ended its turn"))
        .wait_for()
        .await?;
    look(t, &page, "agents-started").await?;
    let sidebar = page.get_by_role("complementary", "Threads");
    let hidden = sidebar.get_by_text("Find the folder").count().await?;
    ensure!(hidden == 0, "a started thread fills the list");
    told.get_by_role("button", "Open thread").click().await?;
    page.get_by_text(contains("From the agent of"))
        .wait_for()
        .await?;
    look(t, &page, "agents-child").await?;
    page.locator(".pc-above").click().await?;
    told.get_by_text(contains("has ended its turn"))
        .wait_for()
        .await?;

    // A secret: typed into a hidden field.
    send(
        &page,
        r#"use request_secret {"label":"GitHub token","reason":"To open a pull request","url":"https://github.com/settings/tokens"}"#,
    )
    .await?;
    let field = page.get_by_label("GitHub token");
    field.fill("hunter2!").await?;
    look(t, &page, "agents-secret").await?;
    field.press("Enter").await?;
    page.get_by_text(contains("\"stored\"")).wait_for().await?;

    let pages = page.get_by_role("navigation", "Workspace pages");
    pages.get_by_role("button", "Automations").click().await?;
    page.get_by_text("No automations yet").wait_for().await?;
    look(t, &page, "automations-none").await?;
    page.get_by_role("button", "New automation").click().await?;
    page.get_by_label("Title").fill("Morning check").await?;
    let prompt = "where\nRun the tests. If some fail, find out why.";
    page.get_by_label("Prompt").fill(prompt).await?;
    let days = page.get_by_role("group", "Days");
    days.get_by_role("button", "Sat").click().await?;
    days.get_by_role("button", "Sun").click().await?;
    look(t, &page, "automations-new").await?;
    page.get_by_role("button", "Save").click().await?;
    let card = page.get_by_role("article", "Morning check");
    card.get_by_text("Weekdays at 09:00").wait_for().await?;
    card.get_by_role("button", "Pause").click().await?;
    card.get_by_role("button", "Resume").click().await?;
    card.get_by_role("button", "Pause").wait_for().await?;
    look(t, &page, "automations").await?;
    card.get_by_role("button", "Run now").click().await?;
    page.get_by_text(contains("Started by \u{201c}"))
        .wait_for()
        .await?;
    turns(&page, 1).await?;
    look(t, &page, "automations-run").await?;
    pages.get_by_role("button", "Automations").click().await?;
    card.get_by_role("button", "Delete").click().await?;
    let dialog = page.get_by_role("dialog", "Delete automation");
    dialog
        .get_by_role("button", "Delete automation")
        .click()
        .await?;
    page.get_by_text("No automations yet").wait_for().await?;
    context.close().await?;
    Ok(())
}

/// Clicks a place of the page in the preview, in its own pixels. `width` is how wide it is.
async fn click_in(page: &Page, width: f64, x: f64, y: f64) -> Result<()> {
    let shown = page.locator(".pc-preview canvas").bounding_box().await?;
    let shown = shown.context("a picture")?;
    let scale = shown.width / width;
    page.mouse()
        .click(shown.x + x * scale, shown.y + y * scale)
        .await
}

/// Waits for a picture of this shape.
async fn picture(page: &Page, shape: &str) -> Result<()> {
    let script = format!(
        "() => {{ const c = document.querySelector('.pc-preview canvas'); return c && c.width > 0 && ({shape}); }}"
    );
    page.wait_for_function(&script).await?;
    Ok(())
}

async fn until(mut ready: impl FnMut() -> bool) -> Result<()> {
    for _ in 0..600 {
        if ready() {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    bail!("it did not happen")
}

async fn a_web_page_on_the_pc_is_used(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let browser = Browser::shared().await?;
    let context = browser.new_context_sized(1440, 900).await?;
    let page = context.new_page().await?;
    let errors = page.collect_errors(|m| m.contains("Failed to load resource"));
    let mut pc = Pc::new(t)?;
    connect(t, &page, &instance.base, &mut pc, "preview").await?;
    send(&page, "where").await?;
    turns(&page, 1).await?;

    page.get_by_role("button", "Open surface").click().await?;
    page.get_by_role("menuitem", "Preview").click().await?;
    page.get_by_text(contains("No web server runs"))
        .wait_for()
        .await?;
    look(t, &page, "preview-none").await?;
    let port = pc.serve()?;
    page.get_by_role("button", contains(format!("localhost:{port}").as_str()))
        .click()
        .await?;
    picture(&page, "c.width > 300").await?;
    page.wait_for_function_with(
        "url => document.querySelector('[aria-label=\"Address\"]')?.value === url",
        json!(format!("http://localhost:{port}/")),
    )
    .await?;

    // The mouse and the keyboard reach the page.
    click_in(&page, shown_width(&page).await?, 100.0, 120.0).await?;
    page.keyboard().type_text("Tea").await?;
    page.keyboard().press("Enter").await?;
    until(|| pc.orders() == "Tea\n").await?;
    page.wait_for_timeout(300).await;
    look(t, &page, "preview").await?;
    page.keyboard().press("F6").await?;
    let on = "() => document.activeElement.getAttribute('aria-label')";
    ensure!(
        page.evaluate(on).await? == json!("Address"),
        "F6 leaves the page"
    );

    // The agent sees the same page, and can change its size.
    send(&page, r#"use preview_snapshot {}"#).await?;
    page.get_by_text(contains("log: ordered"))
        .first()
        .wait_for()
        .await?;
    turns(&page, 2).await?;
    send(
        &page,
        r#"use preview_resize {"mode":"freeform","width":500,"height":400}"#,
    )
    .await?;
    picture(&page, "Math.abs(c.width / c.height - 1.25) < 0.01").await?;
    turns(&page, 3).await?;

    // An element goes to the agent with the next message.
    page.get_by_role("button", "Point at an element for the agent")
        .click()
        .await?;
    let shown = page.locator(".pc-preview canvas").bounding_box().await?;
    let shown = shown.context("a picture")?;
    page.mouse()
        .move_to(
            shown.x + 300.0 * shown.width / 500.0,
            shown.y + 120.0 * shown.width / 500.0,
            3,
        )
        .await?;
    page.locator(".pc-preview-mark").wait_for().await?;
    look(t, &page, "preview-point").await?;
    click_in(&page, 500.0, 300.0, 120.0).await?;
    let chip = page.locator(".agent-context-chip");
    chip.get_by_text(contains("Order")).wait_for().await?;
    let said = chip.get_attribute("title").await?.unwrap_or_default();
    ensure!(said.contains("Selector: `button`"), "{said}");

    let more = page
        .locator(".pc-preview-bar")
        .get_by_role("button", "Size and more");
    more.click().await?;
    page.get_by_role("menuitemradio", contains("Phone"))
        .click()
        .await?;
    picture(&page, "Math.abs(c.width / c.height - 390 / 844) < 0.01").await?;
    look(t, &page, "preview-as-phone").await?;
    more.click().await?;
    page.get_by_role("menuitem", "Close the page")
        .click()
        .await?;
    page.get_by_role("button", contains("localhost:"))
        .wait_for()
        .await?;
    let errors = errors.lock().unwrap().clone();
    ensure!(errors.is_empty(), "errors on the page: {errors:?}");
    context.close().await?;
    Ok(())
}

async fn shown_width(page: &Page) -> Result<f64> {
    let shown = page.locator(".pc-preview canvas").bounding_box().await?;
    Ok(shown.context("a picture")?.width)
}

/// A page of the agent, a picture and a link to a file.
async fn shows(t: &Ctx, page: &Page, pc: &Pc, name: &str, before: usize) -> Result<()> {
    let html = r#"<h3>Sales</h3><div id="chart"></div><style>#chart{height:300px;border-radius:var(--radius);background:var(--chart-1)}</style>
        <script>setTimeout(() => { document.getElementById("chart").style.height = "420px"; }, 50); try { parent.document.title = "broken out"; } catch {}</script>"#;
    let input = json!({ "title": "Sales by month", "html": html, "height": 200 });
    send(page, &format!("use html_render {input}")).await?;
    turns(page, before + 1).await?;
    let grown = "() => document.querySelector('.pc-page iframe')?.height > 450";
    page.wait_for_function(grown).await?;
    let title = page.evaluate("() => document.title").await?;
    ensure!(title != json!("broken out"), "the page reaches Dar");
    look(t, page, &format!("{name}-page")).await?;

    let picture = pc.work.join("a picture.png");
    fs::write(
        &picture,
        include_bytes!("../../../docs/screenshots/files.png"),
    )?;
    let (work, readme) = (pc.work.display(), pc.work.join("read.me"));
    let message = format!(
        "![The mail](<{work}/a picture.png>)\n\nIt starts in [read.me:1]({}:1), not in [x](<{work}/none.png>). ![Gone]({work}/none.png)",
        readme.display()
    );
    send(
        page,
        &format!("use send_to_user {}", json!({ "message": message })),
    )
    .await?;
    turns(page, before + 2).await?;
    let drawn =
        "() => [...document.querySelectorAll('.pc-media img')].some(i => i.naturalWidth > 100)";
    page.wait_for_function(drawn).await?;
    page.get_by_text(contains("Gone: ")).wait_for().await?;
    look(t, page, &format!("{name}-picture")).await?;
    page.get_by_role("button", "read.me:1").click().await?;
    page.locator(".agent-file-code")
        .get_by_text("one")
        .wait_for()
        .await?;
    look(t, page, &format!("{name}-file")).await?;
    Ok(())
}

async fn agents_show_pages_and_files(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let browser = Browser::shared().await?;
    let context = browser.new_context_sized(1440, 900).await?;
    let page = context.new_page().await?;
    let errors = page.collect_errors(|m| m.contains("Failed to load resource"));
    let mut pc = Pc::new(t)?;
    connect(t, &page, &instance.base, &mut pc, "shows").await?;
    shows(t, &page, &pc, "shows", 0).await?;
    page.get_by_role("button", "Close changes").click().await?;
    let link = r#"use link_pull_request {"url":"https://github.com/a/b/pull/7"}"#;
    send(&page, link).await?;
    turns(&page, 3).await?;
    page.get_by_role("link", contains("a/b#7"))
        .wait_for()
        .await?;
    look(t, &page, "shows-links").await?;
    let errors = errors.lock().unwrap().clone();
    ensure!(errors.is_empty(), "errors on the page: {errors:?}");
    context.close().await?;
    Ok(())
}

async fn a_phone_can_do_it_too(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let browser = Browser::shared().await?;
    let context = browser.new_context(ContextOptions::phone(390, 844)).await?;
    let page = context.new_page().await?;
    let mut pc = Pc::new(t)?;
    connect(t, &page, &instance.base, &mut pc, "phone").await?;
    look(t, &page, "phone-new").await?;

    send(&page, "work please").await?;
    turns(&page, 1).await?;
    look(t, &page, "phone-turn").await?;
    send(&page, "ask me").await?;
    let card = page.get_by_role("form", "Approval");
    card.get_by_text("touch run.txt").wait_for().await?;
    look(t, &page, "phone-approval").await?;
    card.get_by_role("button", "Allow").click().await?;
    turns(&page, 2).await?;

    let views = page.locator(".agent-mobile-views");
    shows(t, &page, &pc, "phone", 2).await?;
    fs::remove_file(pc.work.join("a picture.png"))?;
    for name in ["Changes", "Details", "Terminal"] {
        views.get_by_role("button", name).click().await?;
        if name == "Changes" {
            page.get_by_role("tab", "Changes").click().await?;
            page.get_by_role("region", "read.me")
                .first()
                .wait_for()
                .await?;
        }
        look(t, &page, &format!("phone-{}", name.to_lowercase())).await?;
    }
    // A web page on the PC, used with a finger.
    let port = pc.serve()?;
    views.get_by_role("button", "Changes").click().await?;
    page.get_by_role("tab", "Preview").click().await?;
    page.get_by_role("button", contains(format!("localhost:{port}").as_str()))
        .click()
        .await?;
    // Fitted to the phone, and with the page in it: before that a tap meets nothing.
    let drawn = "[...c.getContext('2d').getImageData(0, 0, c.width, 90).data].some((v, i, all) => i % 4 < 3 && Math.abs(v - all[i % 4]) > 100)";
    picture(
        &page,
        &format!("c.width > 300 && c.width < c.height && {drawn}"),
    )
    .await?;
    let shown = page.locator(".pc-preview canvas").bounding_box().await?;
    let shown = shown.context("a picture")?;
    page.evaluate_with(
        "async ([x, y]) => {
            const page = document.querySelector('.pc-preview-page');
            for (const kind of ['pointerdown', 'pointerup']) {
                page.dispatchEvent(new PointerEvent(kind, { clientX: x, clientY: y, pointerType: 'touch', pointerId: 1, bubbles: true }));
            }
        }",
        json!([shown.x + 100.0, shown.y + 120.0]),
    )
    .await?;
    page.get_by_role("button", "Keyboard").click().await?;
    // As a phone's keyboard does it.
    page.keyboard().insert_text("Milj").await?;
    page.keyboard().press("Backspace").await?;
    page.keyboard().insert_text("k").await?;
    page.keyboard().press("Enter").await?;
    until(|| pc.orders() == "Milk\n").await?;
    page.wait_for_timeout(300).await;
    look(t, &page, "phone-preview").await?;
    page.get_by_role("tab", "Changes").click().await?;

    views
        .get_by_role("button", "Back to threads")
        .click()
        .await?;
    let there = "() => document.querySelector('.agent-sidebar').getBoundingClientRect().left >= 0";
    page.wait_for_function(there).await?;
    look(t, &page, "phone-threads").await?;
    let pages = page.get_by_role("navigation", "Workspace pages");
    pages.get_by_role("button", "Automations").click().await?;
    page.get_by_role("button", "New automation").click().await?;
    look(t, &page, "phone-automation").await?;
    context.close().await?;
    Ok(())
}

async fn a_repository_in_dar_becomes_a_project(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let session = login(&instance.base).await?;
    let name = format!("Big {}", &uuid()[..6]);
    repository(t, &session, &name).await?;
    let browser = Browser::shared().await?;
    for (width, height, view) in [(1440, 900, "desktop"), (390, 844, "phone")] {
        let context = browser.new_context_sized(width, height).await?;
        let page = context.new_page().await?;
        let errors = page.collect_errors(|m| m.contains("Failed to load resource"));
        let mut pc = Pc::new(t)?;
        connect(
            t,
            &page,
            &instance.base,
            &mut pc,
            &format!("{view}-repository"),
        )
        .await?;
        page.get_by_role("button", regex("^Project: .*Change project$"))
            .click()
            .await?;
        page.get_by_role("complementary", "Choose project")
            .get_by_role("button", "Add project")
            .click()
            .await?;
        let editor = page.locator("[data-editor-pane]");
        let list = editor.get_by_role("region", "Repositories in Dar");
        list.get_by_role("button", contains(name.as_str()))
            .click()
            .await?;
        look(t, &page, &format!("{view}-repositories")).await?;
        editor.get_by_role("button", "Add project").click().await?;
        page.get_by_role("button", regex(&format!("^Project: {name}")))
            .wait_for()
            .await?;
        send(&page, "work please").await?;
        turns(&page, 1).await?;
        let clone = pc.home.join("dar-repos").join(name.replace(' ', "-"));
        ensure!(clone.join("file-229.txt").exists());
        look(t, &page, &format!("{view}-repository-turn")).await?;
        let errors = errors.lock().unwrap().clone();
        ensure!(errors.is_empty(), "errors on the page: {errors:?}");
        context.close().await?;
    }
    Ok(())
}
