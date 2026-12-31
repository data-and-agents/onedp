for (const block of document.querySelectorAll(".code")) {
  const button = block.querySelector("button");
  const source = block.querySelector("[data-copy-source]") || block.querySelector("code");
  const status = block.querySelector("[role=status]");
  button.hidden = false;
  button.addEventListener("click", async () => {
    try {
      const prompt = source.matches("[data-copy-source]");
      await navigator.clipboard.writeText(prompt ? source.innerText.trim() : source.textContent);
      status.textContent = "Copied";
    } catch {
      const range = document.createRange();
      range.selectNodeContents(source);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      status.textContent = "Selected. Press your copy shortcut.";
    }
  });
}
