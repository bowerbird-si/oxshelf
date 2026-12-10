const root = $wire.$el;
if (root && root.dataset.oxPaletteReady !== '1') {
  root.dataset.oxPaletteReady = '1';
  let timer = null;
  let seq = 0;

  const dispatchQuery = (value) => {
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
