const BOUND = Symbol.for('oxshelf.palette.bound');
const root = $wire.$el;
if (root && !root[BOUND]) {
  root[BOUND] = true;
  let timer = null;
  const readDomSeq = () => {
    const parsed = Number(root.querySelector('[role="menu"]')?.dataset?.seq || 0);
    return Number.isFinite(parsed) && parsed > 0 ? parsed : 0;
  };
  let seq = readDomSeq();

  const dispatchQuery = (value) => {
    const domSeq = readDomSeq();
    if (domSeq > seq) {
      seq = domSeq;
    }
    seq += 1;
    const currentSeq = seq;
    $wire.set_query_seq(value, currentSeq);
  };

  root.addEventListener('input', (event) => {
    const target = event.target;
    if (!(target instanceof HTMLInputElement) || target.dataset.oxCmdkInput !== '1') {
      return;
    }
    if (timer !== null) {
      clearTimeout(timer);
    }
    const nextValue = target.value;
    timer = setTimeout(() => {
      timer = null;
      dispatchQuery(nextValue);
    }, 60);
  });

  root.addEventListener('oxshelf:page-published', () => {
    $wire.refresh_page();
  });

  root.addEventListener('click', (event) => {
    const target = event.target instanceof Element ? event.target : null;
    if (!target) return;
    const item = target.closest('[role="menuitem"]');
    if (!item) return;
    const dialog = root.querySelector('#ox-cmdk-dialog');
    if (dialog instanceof HTMLDialogElement && dialog.open) {
      dialog.close();
    }
  });
}
