// Refresh status without touching unsaved edits, focus or the open details panel.
async function updateStatus() {
  const warning = document.getElementById("disconnected");
  try {
    const response = await fetch("/control", {cache: "no-store"});
    if (!response.ok) throw new Error(response.status);
    const page = new DOMParser().parseFromString(await response.text(), "text/html");
    for (const id of ["feed", "players"]) {
      document.getElementById(id).replaceWith(page.getElementById(id));
    }
    for (const name of ["radiant", "dire"]) {
      const field = 'input[name="' + name + '"]';
      document.querySelector(field).placeholder = page.querySelector(field).placeholder;
    }
    warning.hidden = true;
  } catch {
    warning.hidden = false;
  } finally {
    setTimeout(updateStatus, 5000);
  }
}
setTimeout(updateStatus, 5000);

document.querySelector('form[action="/control/reset"]').addEventListener("submit", (event) => {
  if (!confirm("Clear the current feed, team names and all corrections?")) event.preventDefault();
});

// Saving one form should not lose edits to the other, even on validation failure.
for (const form of document.querySelectorAll('form:not([action="/control/reset"])')) {
  const status = document.createElement("output");
  status.setAttribute("aria-live", "polite");
  form.append(status);
  form.addEventListener("input", () => { status.textContent = "Unsaved"; });
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const button = form.querySelector("button");
    button.disabled = true;
    status.textContent = "Saving…";
    try {
      const response = await fetch(form.action, {
        method: "POST",
        body: new URLSearchParams(new FormData(form)),
      });
      if (!response.ok) throw new Error(await response.text() || "Save failed");
      if (status.textContent === "Saving…") status.textContent = "Saved";
    } catch (error) {
      status.textContent = error.message;
    } finally {
      button.disabled = false;
    }
  });
}
