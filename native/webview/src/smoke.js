(async () => {
  const api = window.floatask;
  const settings = await api.getSettings();
  await new Promise(resolve => setTimeout(resolve, 250));
  const root = document.documentElement;
  const theme = root.dataset.theme;
  root.dataset.theme = 'industrial';
  try {
    const contours = [...document.querySelectorAll('.contour-field--page > i')];
    if (contours.length !== 2) throw Error('Industrial settings contours are missing');
    const reducedMotion = matchMedia('(prefers-reduced-motion: reduce)').matches;
    for (const contour of contours) {
      const style = getComputedStyle(contour);
      const imageUrl = style.backgroundImage.match(/^url\("([^"]+)"\)$/)?.[1];
      if (!imageUrl || !contour.getBoundingClientRect().width) {
        throw Error('Industrial settings contour is not laid out');
      }
      const image = new Image();
      image.src = imageUrl;
      await image.decode();
    }
    if (!reducedMotion) {
      const animations = contours.map(contour =>
        contour.getAnimations().find(animation => animation.animationName?.startsWith('fa-contour-drift-'))
      );
      const durations = [120_000, 160_000];
      if (animations.some((animation, index) => !animation || animation.playState !== 'running' ||
        animation.playbackRate !== 1 || animation.effect.getTiming().duration !== durations[index])) {
        throw Error('Industrial contours must run at their original speed and duration');
      }
      const start = animations.map(animation => animation.currentTime);
      await new Promise(resolve => setTimeout(resolve, 350));
      if (animations.some((animation, index) => animation.currentTime - start[index] < 200)) {
        throw Error('Industrial contours stopped drifting');
      }
    }
  } finally {
    if (theme) root.dataset.theme = theme;
    else delete root.dataset.theme;
  }
  const card = document.querySelector('.card').getBoundingClientRect();
  const save = document.getElementById('saveBtn').getBoundingClientRect();
  if (card.right - save.right > 32 || card.bottom - save.bottom > 20) {
    throw Error('Save is outside the settings footer');
  }
  document.querySelector('[data-panel="general"]').click();
  const upscale = document.getElementById('ocrUpscale');
  const switchTrack = upscale.parentElement.querySelector('i');
  if (upscale.type !== 'checkbox' || getComputedStyle(upscale).opacity !== '0' ||
      !switchTrack || switchTrack.getBoundingClientRect().width < 22) {
    throw Error('OCR upscale switch is missing its themed control');
  }
  const endpoint = document.getElementById('obEndpoint');
  const model = document.getElementById('obModel');
  const gemini = document.querySelector('[data-ob-provider="gemini-native"]');
  const claude = document.querySelector('[data-ob-provider="claude"]');
  if (!endpoint || !model || !gemini || !claude || gemini.hidden || claude.hidden) throw Error('Provider endpoint fields not initialized');
  if (!settings.presets.some(p => p.id === 'claude') || !settings.presets.some(p => p.id === 'gemini-native')) throw Error('Provider list missing');
  const local = await window.__smokeEndpoint();
  for (const [button, name] of [[gemini,'gemini-test'],[claude,'claude-test']]) {
    button.click();
    endpoint.value = local + '/v1';
    endpoint.dispatchEvent(new Event('input', {bubbles:true}));
    model.value = name;
    model.dispatchEvent(new Event('input', {bubbles:true}));
    const key = document.getElementById('obKey');
    key.value = 'mock-only';
    key.dispatchEvent(new Event('input', {bubbles:true}));
    document.getElementById('obTest').click();
    for (let i=0;i<25 && !document.getElementById('obTestResult').classList.contains('ok');i++) {
      await new Promise(resolve=>setTimeout(resolve,40));
    }
    if (!document.getElementById('obTestResult').classList.contains('ok')) throw Error(document.getElementById('obTestResult').textContent);
    document.getElementById('obTestResult').classList.remove('ok');
    await new Promise(resolve=>setTimeout(resolve,600));
    const saved = await api.getSettings();
    if (saved.provider !== button.dataset.obProvider || saved.baseUrl !== endpoint.value || saved.model !== name || !saved.hasApiKey) {
      throw Error('Provider or endpoint not saved');
    }
  }
  return {ok:true,presets:settings.presets.length,ocrLanguages:settings.ocrLanguages.length};
})().then(result => window.ipc.postMessage(JSON.stringify({channel:'host:smoke-result',arg:result})))
.catch(error => window.ipc.postMessage(JSON.stringify({channel:'host:smoke-result',arg:{ok:false,message:String(error)}})));
