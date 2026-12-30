const messageMenu = document.getElementById("message-menu");
let messageMenuTrigger = null;

function openMessageMenu(trigger) {
    if (messageMenu.matches(":popover-open")) {
        messageMenu.hidePopover();
        if (messageMenuTrigger === trigger) return;
    }
    messageMenuTrigger?.setAttribute("aria-expanded", "false");
    messageMenuTrigger = trigger;
    const mark = messageMenu.querySelector('[data-action="read"], [data-action="unread"]');
    const unread = trigger.dataset.unread === "true";
    mark.dataset.action = unread ? "read" : "unread";
    mark.querySelector("span").textContent = unread ? "Mark read from here" : "Mark unread from here";
    const download = messageMenu.querySelector('[data-action="download-attachments"]');
    download.hidden = trigger.dataset.hasAttachments !== "true";
    download.disabled = trigger.dataset.canDownload !== "true";

    const sender = messageMenu.querySelector("[data-sender-command]");
    const action = trigger.dataset.senderAction;
    sender.hidden = !action;
    sender.dataset.action = action || "blocksender";
    sender.querySelector("span").textContent = action === "unblocksender"
        ? "Unblock and move to Inbox" : "Block sender";
    messageMenu.showPopover();
    trigger.setAttribute("aria-expanded", "true");
    const anchor = trigger.getBoundingClientRect();
    const { width, height } = messageMenu.getBoundingClientRect();
    messageMenu.style.left = Math.max(6, Math.min(anchor.right - width, innerWidth - width - 6)) + "px";
    messageMenu.style.top = Math.max(6, anchor.bottom + height + 5 <= innerHeight
        ? anchor.bottom + 5
        : anchor.top - height - 5) + "px";
    messageMenu.querySelector("button").focus({ preventScroll: true });
}

document.addEventListener("click", event => {
    const trigger = event.target.closest(".message-menu-trigger");
    if (!trigger || !event.isTrusted) return;
    event.preventDefault();
    openMessageMenu(trigger);
});

window.addEventListener("blur", () => messageMenu.hidePopover());
window.addEventListener("scroll", () => messageMenu.hidePopover(), { passive: true });

messageMenu.addEventListener("toggle", () => {
    if (!messageMenu.matches(":popover-open")) {
        messageMenuTrigger?.setAttribute("aria-expanded", "false");
        messageMenuTrigger = null;
    }
});

messageMenu.addEventListener("click", event => {
    const choice = event.target.closest("button[data-action]");
    if (!choice || choice.disabled || choice.hidden || !messageMenuTrigger || !event.isTrusted) return;
    const { tab, thread, trash } = document.body.dataset;
    const message = messageMenuTrigger.dataset.message;
    messageMenu.hidePopover();
    if (choice.dataset.action === "download-attachments") {
        downloadAttachments(message);
        return;
    }
    window.ipc.postMessage(JSON.stringify({
        tab: Number(tab), thread, message, trash_folder: trash === "true", action: choice.dataset.action
    }));
});

messageMenu.addEventListener("keydown", event => {
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
    const buttons = [...messageMenu.querySelectorAll("button:not([hidden]):not(:disabled)")];
    const index = buttons.indexOf(document.activeElement);
    const step = event.key === "ArrowDown" ? 1 : -1;
    buttons[(index + step + buttons.length) % buttons.length].focus();
    event.preventDefault();
});


document.addEventListener("click", event => {
    const button = event.target.closest(".attachment-download");
    if (!button || !event.isTrusted) return;
    const { message, attachment } = button.dataset;
    downloadAttachments(message, attachment);
});

function downloadAttachments(message, attachment) {
    const { tab, thread } = document.body.dataset;
    window.ipc.postMessage(JSON.stringify({ tab: Number(tab), thread, message, attachment, all: attachment === undefined }));
}


document.addEventListener("click", event => {
    const toggle = event.target.closest(".attachments-toggle");
    if (!toggle || !event.isTrusted) return;
    const list = document.getElementById(toggle.getAttribute("aria-controls"));
    if (!list) return;
    list.hidden = !list.hidden;
    toggle.setAttribute("aria-expanded", String(!list.hidden));
});
