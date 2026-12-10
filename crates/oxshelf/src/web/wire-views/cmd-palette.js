const root = $wire.$el;
if (root && root.dataset.oxPaletteReady !== '1') {
  root.dataset.oxPaletteReady = '1';
  let timer = null;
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
      $wire.set_query(nextValue);
    }, 30);
  });
}
