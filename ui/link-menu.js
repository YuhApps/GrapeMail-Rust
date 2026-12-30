const linkMenu = document.getElementById("link-menu");
let selectedLink = null;

function mailLinkAt(event) {
    const href = event.target.closest?.("a[href]")?.getAttribute("href");
    return /^(https?:\/\/|mailto:)/i.test(href ?? "") ? href : null;
}

function sendLinkAction(action, link, x = 0, y = 0) {
    window.ipc.postMessage(JSON.stringify({ link, action, x, y }));
}

function openMailLink(event) {
    if (!event.isTrusted || (event.type === "auxclick" && event.button !== 1)) return;
    const href = mailLinkAt(event);
    if (!href) return;
    event.preventDefault();
    sendLinkAction("open", href);
}

function bindMailLinks(doc) {
    // Mail already on disk may still contain links in the old format.
    const prefix = "https://link.grapemail.invalid/";
    for (const anchor of doc.querySelectorAll('a[href^="' + prefix + '"]')) {
        const encoded = anchor.getAttribute("href").slice(prefix.length);
        try {
            const bytes = Uint8Array.from(atob(encoded.replaceAll("-", "+").replaceAll("_", "/")), c => c.charCodeAt(0));
            const url = new URL(new TextDecoder("utf-8", {fatal: true}).decode(bytes));
            if (!["http:", "https:"].includes(url.protocol) || url.username || url.password || url.hostname === "link.grapemail.invalid") throw new Error();
            anchor.href = url.href;
        } catch {
            anchor.removeAttribute("href");
        }
    }
    doc.addEventListener("click", openMailLink, true);
    doc.addEventListener("auxclick", openMailLink, true);
    doc.addEventListener("contextmenu", showLinkMenu);
    doc.addEventListener("pointerdown", dismissOnOutsidePress, true);
    doc.addEventListener("keydown", dismissOnEscape);
    doc.addEventListener("wheel", dismissOnWheel, { passive: true });
}

function closeLinkMenu() {
    if (!linkMenu.matches(":popover-open")) return;
    linkMenu.hidePopover();
    selectedLink = null;
}

function dismissOnOutsidePress(event) {
    if (event.isTrusted && !linkMenu.contains(event.target)) closeLinkMenu();
}

function dismissOnEscape(event) {
    if (event.key !== "Escape" || !linkMenu.matches(":popover-open")) return;
    event.preventDefault();
    closeLinkMenu();
}

function dismissOnWheel(event) {
    if (!linkMenu.contains(event.target)) closeLinkMenu();
}

function showLinkMenu(event) {
    if (!event.isTrusted) return;
    const href = mailLinkAt(event);
    if (!href) return;
    event.preventDefault();
    document.getElementById("message-menu")?.hidePopover();
    const frame = event.view?.frameElement?.getBoundingClientRect();
    selectedLink = href;
    linkMenu.showPopover();
    linkMenu.style.left = `${Math.max(6, Math.min(event.clientX + (frame?.left ?? 0), innerWidth - linkMenu.offsetWidth - 6))}px`;
    linkMenu.style.top = `${Math.max(6, Math.min(event.clientY + (frame?.top ?? 0), innerHeight - linkMenu.offsetHeight - 6))}px`;
    linkMenu.querySelector("button").focus({ preventScroll: true });
}

bindMailLinks(document);
linkMenu.addEventListener("click", event => {
    const action = event.target.closest("[data-link-action]")?.dataset.linkAction;
    if (!event.isTrusted || !action || !selectedLink) return;
    const { x, y, width, height } = event.target.getBoundingClientRect();
    const link = selectedLink;
    closeLinkMenu();
    sendLinkAction(action, link, x + width / 2, y + height / 2);
});

linkMenu.addEventListener("keydown", event => {
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
    const items = [...linkMenu.querySelectorAll("button")];
    const step = event.key === "ArrowDown" ? 1 : -1;
    items[(items.indexOf(document.activeElement) + step + items.length) % items.length].focus();
    event.preventDefault();
});
