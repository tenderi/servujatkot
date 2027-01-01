const t = (en, fi) => document.documentElement.lang === "fi" ? fi : en;
// Refresh status without touching unsaved edits, focus or the open details panel.
async function updateStatus() {
  const warning = document.getElementById("disconnected");
  try {
    const response = await fetch("/control", {cache: "no-store"});
    if (!response.ok) throw new Error(response.status);
    const page = new DOMParser().parseFromString(await response.text(), "text/html");
    for (const id of ["feed", "players", "air"]) {
      document.getElementById(id).replaceWith(page.getElementById(id));
    }
    for (const name of ["radiant", "dire"]) {
      const field = 'input[name="' + name + '"]';
      document.querySelector(field).placeholder = page.querySelector(field).placeholder;
    }
    const options = page.getElementById("talent").options;
    Array.from(document.getElementById("talent").options).forEach((item, i) => { item.text = options[i].text; });
    warning.hidden = true;
  } catch {
    warning.hidden = false;
  } finally {
    setTimeout(updateStatus, 5000);
  }
}
setTimeout(updateStatus, 5000);

document.querySelector('form[action="/control/reset"]').addEventListener("submit", (event) => {
  if (!confirm(t("Clear the current feed, teams, series, timer and corrections and switch to Starting soon?","Nollataanko peli, joukkueet, sarja, ajastin ja korjaukset ja siirrytäänkö aloitusruutuun?"))) event.preventDefault();
});

// Saving one form should not lose edits to the other, even on validation failure.
for (const form of document.querySelectorAll('form:not([action="/control/reset"]):not([action="/control/style"])')) {
  const status = document.createElement("output");
  status.setAttribute("aria-live", "polite");
  form.append(status);
  form.addEventListener("input", () => { status.textContent = t("Unsaved","Tallentamatta"); });
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const button = event.submitter || form.querySelector("button");
    const params = new URLSearchParams(new FormData(form));
    if (button.name) params.set(button.name, button.value);
    button.disabled = true;
    status.textContent = t("Saving…","Tallennetaan…");
    try {
      const response = await fetch(form.action, {
        method: "POST",
        body: params,
      });
      if (!response.ok) throw new Error(await response.text() || t("Save failed","Tallennus epäonnistui"));
      if (button.name === "scene" || form.action.endsWith("/pause")) {
        const page = new DOMParser().parseFromString(await response.text(), "text/html");
        document.getElementById("air").replaceWith(page.getElementById("air"));
      }
      if (button.name === "scene") {
        for (const tile of form.querySelectorAll('button[name="scene"]')) tile.setAttribute("aria-pressed", tile === button);
      }
      if (status.textContent === t("Saving…","Tallennetaan…")) status.textContent = t("Saved","Tallennettu");
    } catch (error) {
      status.textContent = error.message;
    } finally {
      button.disabled = false;
    }
  });
}
