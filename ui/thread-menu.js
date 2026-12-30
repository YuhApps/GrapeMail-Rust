const { menu, dark, items, enabled, snooze } = threadData;
const send = (type, fields = {}) => window.ipc.postMessage(JSON.stringify({ type, menu, ...fields }));
const popup = document.querySelector(".mail-menu");
popup.dataset.dark = dark;

let form;
let error;

if (snooze) {
    popup.classList.add("snooze-menu");
    if (snooze.current) {
        const current = document.createElement("p");
        current.className = "snooze-current";
        current.textContent = "Returns " + snooze.current;
        popup.append(current);
    }
}

const buttons = items.map((item, index) => {
    const button = document.createElement("button");
    button.type = "button";
    button.setAttribute("role", "menuitem");
    button.disabled = !enabled;
    button.classList.toggle("destructive", item.destructive);
    button.innerHTML = item.icon;
    button.append(document.createTextNode(item.title));
    if (index === snooze?.custom_index) {
        button.setAttribute("aria-expanded", "false");
        button.setAttribute("aria-controls", "snooze-custom");
        const arrow = document.createElement("span");
        arrow.className = "snooze-chevron";
        arrow.setAttribute("aria-hidden", "true");
        arrow.textContent = "›";
        button.append(arrow);
    }
    button.addEventListener("click", event => {
        if (!event.isTrusted) return;
        if (index === snooze?.custom_index) toggleCustomSnooze();
        else send("activate", { index });
    });
    popup.append(button);
    return button;
});

function toggleCustomSnooze() {
    const trigger = buttons[snooze.custom_index];
    if (!form) {
        form = document.createElement("form");
        form.id = "snooze-custom";
        form.className = "snooze-form";
        form.setAttribute("aria-label", "Custom snooze date and time");
        form.hidden = true;
        form.innerHTML = `
            <div class="snooze-fields">
                <label>Date<input name="date" aria-label="Date, year-month-day" placeholder="YYYY-MM-DD" maxlength="10" required></label>
                <label>Time<input name="time" aria-label="Time, 24-hour clock" placeholder="HH:MM" maxlength="5" required></label>
            </div>
            <p role="status" class="snooze-error"></p>
            <button type="submit">Set snooze</button>`;
        const date = form.elements.namedItem("date");
        const time = form.elements.namedItem("time");
        date.value = snooze.date;
        time.value = snooze.time;
        error = form.querySelector(".snooze-error");
        form.addEventListener("submit", event => {
            event.preventDefault();
            if (event.isTrusted) send("activate", { index: snooze.custom_index,
                custom: date.value.trim() + " " + time.value.trim() });
        });
        trigger.after(form);
    }
    const expanded = form.hidden;
    trigger.setAttribute("aria-expanded", String(expanded));
    form.hidden = !expanded;
    if (expanded) form.elements.namedItem("date").focus({ preventScroll: true });
    else showSnoozeError("");
}

function showSnoozeError(message) {
    if (error) error.textContent = message;
}

window.addEventListener("load", () => send("ready"), { once: true });
if (snooze) {
    const padding = getComputedStyle(document.body);
    const verticalPadding = parseFloat(padding.paddingTop) + parseFloat(padding.paddingBottom);
    new ResizeObserver(() => {
        send("resize", { height: Math.ceil(popup.getBoundingClientRect().height + verticalPadding) });
    }).observe(popup);
}
window.addEventListener("blur", () => send("dismiss"));
document.addEventListener("contextmenu", event => event.preventDefault());
document.addEventListener("pointerdown", event => {
    if (!popup.contains(event.target)) send("dismiss");
});
document.addEventListener("keydown", event => {
    if (event.key === "Escape") {
        event.preventDefault();
        send("dismiss");
        return;
    }
    if (form?.contains(document.activeElement) || !enabled || (event.key !== "ArrowDown" && event.key !== "ArrowUp")) return;
    event.preventDefault();
    const index = buttons.indexOf(document.activeElement);
    const next = index === -1
        ? (event.key === "ArrowDown" ? 0 : buttons.length - 1)
        : (index + (event.key === "ArrowDown" ? 1 : -1) + buttons.length) % buttons.length;
    buttons[next]?.focus();
});
