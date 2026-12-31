(() => {
  const transcript = document.querySelector(".chat-transcript");
  const suggestions = document.querySelector(".chat-followups");
  const status = document.getElementById("chat-status");
  const reset = document.getElementById("chat-reset");
  const turns = new Map();
  const completed = new Set();
  const reducedMotion = matchMedia("(prefers-reduced-motion: reduce)");

  function activate(turn, key) {
    const question = turn.querySelector("h3");
    const copy = turn.querySelector(".chat-copy");
    const copyStatus = turn.querySelector("[data-copy-status]");
    const path = [...turn.querySelectorAll(".trace-path li")];
    const trace = turn.querySelector(".chat-trace");
    const response = turn.querySelector(".chat-response");
    const replay = turn.querySelector("[data-replay]");
    const skip = turn.querySelector("[data-skip]");
    let timer;

    function finish() {
      clearInterval(timer);
      for (const node of path) node.classList.add("reached");
      trace.classList.remove("tracing");
      if (!completed.has(key)) {
        completed.add(key);
        status.textContent = "Recorded answer ready.";
        updateSuggestions();
      }
      response.hidden = false;
      replay.hidden = false;
      if (document.activeElement === skip) replay.focus();
      skip.hidden = true;
    }

    function play() {
      clearInterval(timer);
      if (reducedMotion.matches) {
        finish();
        return;
      }
      skip.hidden = false;
      if (document.activeElement === replay) skip.focus();
      replay.hidden = true;
      trace.classList.add("tracing");
      for (const node of path) node.classList.remove("reached");
      let index = 0;
      path[index++].classList.add("reached");
      timer = setInterval(() => {
        path[index++].classList.add("reached");
        if (index === path.length) finish();
      }, 390);
    }

    copy.hidden = false;
    copy.addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(question.textContent);
        copy.textContent = "Copied";
        copyStatus.textContent = "Copied question.";
      } catch {
        const range = document.createRange();
        range.selectNodeContents(question);
        const selection = window.getSelection();
        selection.removeAllRanges();
        selection.addRange(range);
        copy.textContent = "Selected";
        copyStatus.textContent = "Question selected. Press your copy shortcut.";
      }
    });
    replay.addEventListener("click", play);
    skip.addEventListener("click", finish);
    return {play, cancel: () => clearInterval(timer)};
  }

  const buttons = [...suggestions.querySelectorAll("[data-follow]")];

  function updateSuggestions() {
    const waiting = turns.size !== completed.size;
    buttons.forEach(button => {
      const key = button.dataset.follow;
      button.hidden = waiting || turns.has(key) ||
        (key !== "plots" && !completed.has("plots")) ||
        (key === "number" && !completed.has("model"));
    });
    suggestions.hidden = buttons.every(button => button.hidden);
  }

  for (const button of buttons) {
    button.addEventListener("click", () => {
      const key = button.dataset.follow;
      if (turns.has(key) || button.hidden) return;
      const fragment = document.getElementById(`turn-${key}`).content.cloneNode(true);
      const turn = fragment.querySelector(".chat-turn");
      transcript.append(fragment);
      transcript.hidden = false;
      reset.hidden = false;
      const trace = activate(turn, key);
      turns.set(key, trace);
      updateSuggestions();
      status.textContent = "Question added to the conversation.";
      turn.querySelector(".chat-question").focus({preventScroll:true});
      turn.scrollIntoView({block:"nearest"});
      trace.play();
    });
  }

  reset.addEventListener("click", () => {
    for (const trace of turns.values()) trace.cancel();
    turns.clear();
    completed.clear();
    transcript.replaceChildren();
    transcript.hidden = true;
    reset.hidden = true;
    status.textContent = "Conversation reset.";
    updateSuggestions();
    buttons[0].focus();
  });
})();
