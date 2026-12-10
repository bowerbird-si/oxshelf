const BOUND = Symbol.for('oxshelf.library.bound');
const root = $wire.$el;
if (root && !root[BOUND]) {
  root[BOUND] = true;
  let timer = null;
  root.addEventListener('input', (event) => {
    const target = event.target;
    if (!(target instanceof HTMLInputElement) || target.dataset.oxLibQ !== '1') {
      return;
    }
    if (timer !== null) {
      clearTimeout(timer);
    }
    const nextValue = target.value;
    timer = setTimeout(() => {
      timer = null;
      $wire.set_query(nextValue);
    }, 100);
  });

  root.addEventListener('click', (event) => {
    const target = event.target instanceof Element ? event.target : null;
    if (!target) return;
    const tagBtn = target.closest('[data-ox-lib-tag]');
    if (tagBtn instanceof HTMLElement) {
      event.preventDefault();
      $wire.toggle_tag(tagBtn.dataset.oxLibTag || '');
    }
  });
}
