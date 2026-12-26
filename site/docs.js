const root = document.documentElement;
const theme = document.querySelector('#theme');
const menu = document.querySelector('#menu');
const input = document.querySelector('.lookup input');
const results = document.querySelector('#results');
const dark = () => (root.dataset.theme || (matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light')) === 'dark';
try { root.dataset.theme = localStorage.getItem('atlas-theme') || ''; } catch {}
function updateTheme() {
  theme.textContent = dark() ? '☀' : '☾';
}
updateTheme();
theme.onclick = () => {
  root.dataset.theme = dark() ? 'light' : 'dark';
  updateTheme();
  try { localStorage.setItem('atlas-theme', root.dataset.theme); } catch {}
};
root.classList.add('interactive');
function navigation(open) {
  menu.setAttribute('aria-expanded', String(open));
  root.classList.toggle('open', open);
}
menu.onclick = () => navigation(!root.classList.contains('open'));
let index;
async function search() {
  const query = input.value.trim().toLowerCase();
  results.hidden = !query;
  if (!query) return;
  try {
    index ||= fetch('/search-index.json').then(r => r.json());
    const entries = await index;
    if (input.value.trim().toLowerCase() !== query) return;
    const hits = entries.filter(([,title,text]) => (title+' '+text).toLowerCase().includes(query))
      .sort((a,b) => Number(b[1].toLowerCase().includes(query))-Number(a[1].toLowerCase().includes(query)));
    results.textContent = hits.length ? '' : 'No matching sections';
    for (const [url,label] of hits.slice(0,10)) {
      const link = document.createElement('a');
      link.href = url;
      link.textContent = label;
      link.onclick = () => results.hidden = true;
      results.append(link);
    }
  } catch { index = null; results.textContent = 'Search unavailable. Try again.'; }
}
input.oninput = input.onfocus = search;
document.addEventListener('keydown', e => {
  if (e.key === '/' && !e.metaKey && !e.ctrlKey && e.target !== input) {
    e.preventDefault(); input.focus(); input.select();
  }
  if (e.key === 'Escape') {
    if (!results.hidden) input.focus();
    results.hidden = true;
    navigation(false);
  }
  if (e.target === input && !results.hidden) {
    if (e.key === 'Enter') results.querySelector('a')?.click();
    if (e.key === 'ArrowDown') results.querySelector('a')?.focus();
  }
});
for (const event of ['click','focusin']) document.addEventListener(event,e => {
  if (!e.target.closest('.lookup')) results.hidden = true;
});
