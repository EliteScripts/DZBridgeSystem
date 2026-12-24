// Récit du voyage : l'étape choisie pilote la carte. Sans JavaScript, tout le texte reste visible.
const section = document.querySelector(".voyage");
const boutons = [...section.querySelectorAll("[data-etape]")];
function choisir(n) {
  section.dataset.actif = n;
  for (const b of boutons) {
    const actif = b.dataset.etape === String(n);
    b.setAttribute("aria-expanded", actif);
    b.parentElement.classList.toggle("actif", actif);
  }
}
for (const b of boutons) b.addEventListener("click", () => choisir(b.dataset.etape));
choisir(1);
