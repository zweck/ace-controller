// This socket is the entire grant. Keep it, its frames and its input out of
// chat RPC, browser storage, service worker caches and notification links.
export function openBrowserHandoff(approval, notice) {
  if (document.hidden || window.top !== window || document.getElementById("browserViewer") || location.protocol !== "https:") return;
  const dialog = document.createElement("dialog");
  dialog.id = "browserViewer";
  dialog.setAttribute("aria-labelledby", "browserTitle");
  dialog.innerHTML = `
    <header>
      <strong id="browserTitle">Browser handoff</strong>
      <label><input type="checkbox"> Low data</label>
    </header>
    <p role="status">Connecting to the practice tab…</p>
    <canvas width="400" height="440" aria-label="Simulated sign-in. Tap the code field and enter 2468."></canvas>
    <input class="handoff-keys" type="text" inputmode="numeric" enterkeyhint="go"
      autocorrect="off" autocomplete="off" spellcheck="false" aria-label="Send practice digits">
    <aside>Offline practice only. Never enter real credentials. Closing this viewer cancels the handoff.</aside>
    <footer>
      <button class="genui-btn">Cancel</button>
      <button class="genui-btn genui-primary" disabled>Return to agent</button>
    </footer>`;
  const canvas = dialog.querySelector("canvas");
  const ctx = canvas.getContext("2d");
  const status = dialog.querySelector("p");
  const [cancel, handback] = dialog.querySelectorAll("button");
  const [lowData, keys] = dialog.querySelectorAll("input");
  lowData.checked = !!navigator.connection?.saveData;
  document.body.append(dialog);
  dialog.showModal();

  const socket = new WebSocket(`wss://${location.host}/api/chats/${approval.chat_id}/browser-handoff/${approval.id}`);
  let pending = false, timer, idle = 0, visible = false, ended = false, returning = false;
  let confirmation = null, discardFrame = false;
  function send(type, fields = {}) {
    if (ended || socket.readyState !== WebSocket.OPEN) return;
    if (socket.bufferedAmount > 4096) return close("Connection stalled. Handoff cancelled.");
    socket.send(JSON.stringify({ type, ...fields }));
  }
  function close(message) {
    if (ended) return;
    ended = true;
    confirmation = null;
    clearTimeout(timer);
    document.removeEventListener("visibilitychange", visibility);
    window.removeEventListener("pagehide", cancelSession);
    socket.close();
    keys.value = "";
    canvas.width = 0;
    dialog.close();
    dialog.remove();
    if (message) notice(message);
  }
  function cancelSession() {
    send("cancel");
    close();
  }
  function pull() {
    clearTimeout(timer);
    if (ended || returning || pending || document.hidden || socket.readyState !== WebSocket.OPEN) return;
    pending = true;
    discardFrame = false;
    send("frame", { low_data: lowData.checked, refresh: !visible });
  }
  function visibility() {
    if (document.hidden) {
      // Also discard a frame still in transit or being decoded.
      discardFrame = true;
      visible = false;
      down = null;
      handback.disabled = true;
      keys.value = "";
      keys.blur();
      ctx.clearRect(0, 0, canvas.width, canvas.height);
      clearTimeout(timer);
    } else pull();
  }
  function input(type, fields) {
    if (!visible || confirmation || returning || document.hidden) return;
    send(type, fields);
    idle = 0;
    pull();
  }
  socket.onopen = pull;
  socket.onclose = () => close(visible
    ? "Browser handoff ended without a confirmed return."
    : "This handoff is unavailable, expired or already open.");
  socket.onmessage = async ({ data }) => {
    if (ended) return;
    if (data === "returned") return close("Control returned to the agent.");
    if (typeof data === "string" && data.startsWith("ready:")) {
      confirmation = data.slice(6);
      keys.blur();
      status.textContent = "Signed in. Return control when you’re ready.";
      handback.disabled = !visible || document.hidden || pending;
      return;
    }
    if (data === "incomplete") {
      status.textContent = "Complete the practice sign-in first.";
      returning = false;
      return pull();
    }
    if (data === "same") {
      idle++;
    } else if (data instanceof Blob) {
      try {
        const frame = await createImageBitmap(data);
        if (!ended && !discardFrame && !document.hidden) ctx.drawImage(frame, 0, 0);
        frame.close();
      } catch {
        return close("Could not display the practice tab.");
      }
      if (ended) return;
      if (!discardFrame && !document.hidden) {
        if (!visible && !confirmation) status.textContent = "Practice only · Tap the code field to type.";
        visible = true;
        if (confirmation && !returning) handback.disabled = false;
      }
      idle = 0;
    } else return;
    // A slow connection or decoder cannot build up a queue of old frames.
    pending = false;
    if (discardFrame || document.hidden) return pull();
    timer = setTimeout(pull, idle >= 3 ? 1200 : lowData.checked ? 500 : 170);
  };
  lowData.onchange = pull;
  cancel.onclick = cancelSession;
  dialog.oncancel = (e) => {
    e.preventDefault();
    cancelSession();
  };
  handback.onclick = (e) => {
    if (!e.isTrusted || !visible || document.hidden || !confirmation || returning || handback.disabled) return;
    returning = true;
    handback.disabled = true;
    status.textContent = "Returning control…";
    send("handback", { confirmation });
  };
  window.addEventListener("pagehide", cancelSession);
  document.addEventListener("visibilitychange", visibility);

  // Map the displayed image back to the fixed CSS viewport in the host tab.
  let down;
  // A compatibility mouse event after touchend would blur the phone input.
  canvas.onmousedown = (event) => event.preventDefault();
  canvas.onpointerdown = (e) => {
    if (!e.isTrusted || !visible || !e.isPrimary || e.button !== 0) return;
    canvas.setPointerCapture(e.pointerId);
    down = e;
  };
  canvas.onpointercancel = () => { down = null; };
  canvas.onpointerup = (e) => {
    if (!e.isTrusted || !down || e.pointerId !== down.pointerId) return;
    const rect = canvas.getBoundingClientRect();
    const dy = down.clientY - e.clientY;
    down = null;
    if (Math.abs(dy) > 8) return input("scroll", { delta: Math.round(dy * canvas.height / rect.height) });
    const x = Math.floor((e.clientX - rect.left) * canvas.width / rect.width);
    const y = Math.floor((e.clientY - rect.top) * canvas.height / rect.height);
    if (x < 0 || y < 0 || x >= canvas.width || y >= canvas.height) return;
    input("tap", { x, y });
    if (!confirmation && y < 300) keys.focus({ preventScroll: true });
    else keys.blur();
  };
  canvas.onwheel = (e) => {
    e.preventDefault();
    if (e.isTrusted) input("scroll", { delta: Math.round(e.deltaY) });
  };
  // Use an actual input for phone keyboards. Clear every edit immediately.
  dialog.onkeydown = (e) => e.stopPropagation();
  dialog.onpaste = dialog.ondrop = (e) => {
    e.preventDefault();
    e.stopPropagation();
  };
  keys.onkeydown = (e) => {
    e.stopPropagation();
    if (!e.isTrusted) return;
    if (e.key === "Enter" || e.key === "Backspace") {
      e.preventDefault();
      input(e.key.toLowerCase());
    }
  };
  keys.onbeforeinput = (e) => {
    if (e.isTrusted && e.inputType === "deleteContentBackward") {
      e.preventDefault();
      input("backspace");
    }
  };
  keys.oninput = (e) => {
    const text = keys.value;
    keys.value = "";
    if (e.isTrusted && e.inputType === "insertText" && /^[0-9]{1,4}$/.test(text)) input("digits", { text });
  };
}
