const BOUND = Symbol.for('oxshelf.navTree.bound');
const root = $wire.$el;
if (root && !root[BOUND]) {
  root[BOUND] = true;
  root.addEventListener('oxshelf:page-published', () => {
    $wire.refresh_page();
  });
}
