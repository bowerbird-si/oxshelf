const BOUND = Symbol.for('oxshelf.pageMenu.bound');
const root = $wire.$el;
if (root && !root[BOUND]) {
  root[BOUND] = true;
  root.addEventListener('oxshelf:page-published', () => {
    $wire.refresh_page();
  });
}
