const labels = document.createElement("div");
labels.id = "grapemail-label-menu";
labels.setAttribute("role", "group");
labels.setAttribute("aria-label", "Labels");
const style = document.createElement("style");
style.textContent = `
html, body { margin: 0; height: 100%; overflow: hidden; background: transparent; }
body { box-sizing: border-box; padding: 8px; }
#grapemail-label-menu {
    height: 100%; box-sizing: border-box; padding: 6px;
    overflow: auto; border: 1px solid #e4deec; border-radius: 8px;
    background: #fff; color: #252039; box-shadow: 0 5px 18px #0002;
    --hover: #ebe1fb; --accent: #6039aa; color-scheme: light;
}
#grapemail-label-menu[data-dark="true"] {
    border-color: #463d57; background: #242032; color: #f1ecfb;
    --hover: #453268; --accent: #c8aaff; color-scheme: dark;
}
#grapemail-label-menu button {
    display: flex; align-items: center; gap: 8px; width: 100%; height: 32px;
    box-sizing: border-box; padding: 0 8px; border: 0; border-radius: 6px;
    background: transparent; color: inherit; font: 13px "Google Sans Flex",system-ui;
    text-align: left; cursor: pointer;
}
#grapemail-label-menu button:is(:hover, :focus-visible) { background: var(--hover); outline: none; }
#grapemail-label-menu button[aria-checked="true"] svg { color: var(--accent); }
#grapemail-label-menu svg { width: 16px; height: 16px; flex: none; pointer-events: none; }
#grapemail-label-menu span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
#grapemail-label-menu p { margin: 6px 8px; font: 13px "Google Sans Flex",system-ui; }
`;
document.head.append(style);
document.body.append(labels);

const { menu, dark, choices, icons, accent, hover } = labelData;
const send = (type, fields = {}) => window.ipc.postMessage(JSON.stringify({ type, menu, ...fields }));

labels.dataset.dark = dark;
labels.style.setProperty("--accent", accent);
labels.style.setProperty("--hover", hover);
if (!choices.length) {
    const empty = document.createElement("p");
    empty.textContent = "No custom labels in this account.";
    labels.append(empty);
}
for (const choice of choices) {
    const button = document.createElement("button");
    button.type = "button";
    button.setAttribute("role", "checkbox");
    button.title = choice.name;
    const icon = document.createElement("i");
    icon.setAttribute("aria-hidden", "true");
    const name = document.createElement("span");
    name.textContent = choice.name;
    const update = checked => {
        button.setAttribute("aria-checked", checked);
        icon.innerHTML = icons[Number(checked)];
    };
    update(choice.checked);
    button.append(icon, name);
    button.addEventListener("click", event => {
        if (!event.isTrusted) return;
        const checked = button.getAttribute("aria-checked") !== "true";
        update(checked);
        send("toggle", { label: choice.id, checked });
    });
    labels.append(button);
}

window.addEventListener("load", () => send("ready"), { once: true });
window.addEventListener("focus", () => labels.querySelector("button")?.focus({ preventScroll: true }));
window.addEventListener("blur", () => send("dismiss"));
document.addEventListener("pointerdown", event => {
    if (!labels.contains(event.target)) send("dismiss");
});
document.addEventListener("keydown", event => {
    if (event.key === "Escape") {
        event.preventDefault();
        send("dismiss");
    }
});
labels.addEventListener("keydown", event => {
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
    const buttons = [...labels.querySelectorAll("button")];
    if (!buttons.length) return;
    const index = buttons.indexOf(document.activeElement);
    const step = event.key === "ArrowDown" ? 1 : -1;
    buttons[(index + step + buttons.length) % buttons.length].focus();
    event.preventDefault();
});
