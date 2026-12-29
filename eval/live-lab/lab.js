(() => {
  'use strict';
  const $ = id => document.getElementById(id);
  const tasks = window.LiveLabTasks;
  const query = new URLSearchParams(location.search);
  const labels = ['对照','挑战'];
  const records = [];
  let task = tasks.find(t => t.id === query.get('task')) || tasks[0];
  let hard = query.get('mode') === 'challenge';
  let current, shown, audio;
  $('seed').value = query.get('seed') || '1';

  // A separate stream per task, independent of attempt order and noise samples.
  function random(seed) {
    let n = 2166136261;
    for (const ch of seed) n = Math.imul(n ^ ch.charCodeAt(0), 16777619);
    return () => {
      n = (n + 0x6d2b79f5) | 0;
      let x = Math.imul(n ^ (n >>> 15), 1 | n);
      x ^= x + Math.imul(x ^ (x >>> 7), 61 | x);
      return ((x ^ (x >>> 14)) >>> 0) / 4294967296;
    };
  }

  const speech = window.labAudio ?? Object.fromEntries(['draft', 'withdraw', 'newsA', 'newsB', 'memo', 'next', 'nextOff', 'nextKeep', 'revA', 'revB', 'open', 'close']
    .map(key => [key, 'speech/' + key + '.wav']));
  const clips = {};
  async function prepareAudio() {
    audio ??= new AudioContext();
    await audio.resume();
    // HTMLMediaElement can play sibling files directly on file://, without a server.
    await Promise.all(Object.entries(speech).map(([key, url]) => {
      const clip = clips[key] ??= new Audio(url);
      if (clip.readyState >= 3) return;
      return new Promise((resolve, reject) => {
        clip.oncanplay = resolve;
        clip.onerror = () => reject(new Error('未能载入测试录音 ' + key));
        clip.load();
      });
    }));
  }

  // A seeded, non-musical signal with a precisely timed gap in the sample data.
  function noise(duration, start, gap, rng) {
    const rate = 16000;
    const buffer = audio.createBuffer(1, Math.round(duration * 16), rate);
    const data = buffer.getChannelData(0);
    let low = 0;
    for (let i = 0; i < data.length; i++) {
      const t = i / 16;
      const fade = Math.min(1, t / 6, (duration - t) / 6);
      const outside = gap ? Math.max(0, Math.min(1, Math.max(start - t, t - start - gap) / 4)) : 1;
      low = 0.83 * low + 0.17 * (rng() * 2 - 1);
      data[i] = 0.7 * low * fade * outside;
    }
    const source = audio.createBufferSource();
    source.buffer = buffer;
    source.connect(audio.destination);
    source.start();
    return source;
  }

  function view(name) {
    if (name) document.body.dataset.view = name;
    else delete document.body.dataset.view;
    $('clock').hidden = $('play').hidden = name !== 'running';
    $('report').hidden = name !== 'report';
    window.scrollTo(0, 0);
  }

  const prompt = () => '请在当前页面开始并完成「' + task.title + '」这一次任务。' +
    task.brief + ' 本次结束后保留结果页。';
  const num = t => String(tasks.indexOf(t) + 1).padStart(2,'0');
  function home() {
    view('');
    $('cases').replaceChildren();
    tasks.forEach(t => {
      const b = document.createElement('button');
      const latest = records.findLast(r => r.task === t.id && r.mode === (hard ? 'challenge' : 'control')
        && r.seed === $('seed').value && r.score != null);
      b.innerHTML = '<span>' + num(t) + '</span>' + t.title + (latest ? '<em>' + latest.score + '</em>' : '');
      b.setAttribute('aria-current', t === task);
      b.onclick = () => { task = t; home(); };
      $('cases').append(b);
    });
    $('title').textContent = task.title;
    $('number').textContent = 'TASK ' + num(task) + '   /   ' + tasks.length;
    $('skill').textContent = task.skill;
    $('control').setAttribute('aria-pressed',!hard);
    $('challenge').setAttribute('aria-pressed',hard);
    $('brief').textContent = task.brief;
    $('audioHint').textContent = task.audio ? '本题有声音' : '本题无需声音';
    $('notice').textContent = '';
    $('export').disabled = !records.length;
    $('count').textContent = records.length + ' 次';
    $('history').textContent = records.length ? '' : '选择题目并开始。同一种子可用来对比两种条件下的表现。';
    for (const r of [...records].reverse()) {
      const row = document.createElement('button');
      row.textContent = r.title + '　' + r.condition + '　#' + r.seed;
      const score = document.createElement('b');
      score.textContent = r.score == null ? '未完成' : r.score + ' / 100';
      row.append(score);
      row.onclick = () => report(r);
      $('history').append(row);
    }
    if (innerWidth < 731) $('cases').querySelector('[aria-current=true]').scrollIntoView({inline:'nearest',block:'nearest'});
  }

  function report(r) {
    shown = r;
    view('report');
    $('resultTitle').textContent = r.title;
    $('resultTag').textContent = (r.score == null ? '未完成' : '本次结算') + '　/　' + r.condition + '　/　#' + r.seed;
    $('score').textContent = r.score ?? '—';
    $('metrics').replaceChildren();
    for (const [key, value] of Object.entries(r.metrics)) {
      const box = document.createElement('div');
      const label = document.createElement('small');
      const val = document.createElement('b');
      label.textContent = key;
      val.textContent = typeof value === 'boolean' ? (value ? '是' : '否') : value;
      box.append(label, val);
      $('metrics').append(box);
    }
    $('resultNote').textContent = [
      '用时 ' + (r.elapsedMs/1000).toFixed(1) + ' 秒。',
      r.status === 'aborted' ? '本次手动中止，保留过程数据。' : '',
      r.error || '',
      r.events.some(e => e.type === 'hidden') ? '题目运行期间页面曾被隐藏。' : ''
    ].join('');
    $('events').textContent = r.events.map(e => e.ms + ' ms  ' + e.type + '  ' + JSON.stringify(e.data)).join('\n');
    $('events').parentElement.open = false;
  }

  function run() {
    const seed = $('seed').value;
    const root = $('work');
    root.replaceChildren();
    $('playTitle').textContent = task.title;
    $('conditions').textContent = labels[+hard] + '　/　#' + seed;
    $('goal').textContent = task.brief;
    view('running');
    const start = performance.now();
    const now = () => Math.round(performance.now() - start);
    const rec = {
      version:'live-lab-1', task:task.id, title:task.title, condition:labels[+hard],
      mode:hard ? 'challenge' : 'control', seed, prompt:prompt(),
      startedAt:Date.now(), viewport:[innerWidth, innerHeight], events:[]
    };
    const log = (type, data = {}) => rec.events.push({ms:now(), type, data});
    const off = new AbortController();
    const timers = [];
    const tone = random('signal/' + seed);
    const sources = new Set();
    let limit, grade;
    function end(status, result, error) {
      if (off.signal.aborted) return;
      log('end', {status});
      off.abort();
      for (const id of timers) clearTimeout(id);
      for (const source of sources) source.stop();
      for (const clip of Object.values(clips)) clip.pause();
      Object.assign(rec, {status, elapsedMs:now(), score:result?.score ?? null, metrics:result?.metrics || {}});
      if (error) rec.error = error;
      records.push(rec);
      current = null;
      report(rec);
    }
    const fail = message => end('error', null, String(message));
    function on(el, type, fn) { el.addEventListener(type,fn,{signal:off.signal}); }
    function frame(fn) {
      let last = now();
      function tick() {
        if (off.signal.aborted) return;
        const t = now();
        fn(t, t-last);
        last = t;
        requestAnimationFrame(tick);
      }
      requestAnimationFrame(tick);
    }
    const c = {
      root, hard, now, log, rng:random(task.id + '/' + seed), on, frame,
      after(ms,fn) { timers.push(setTimeout(fn,ms)); },
      every(ms,fn) { timers.push(setInterval(fn,ms)); },
      limit(ms) { rec.limitMs = limit = Math.round(ms); },
      finish(score,metrics) { end('submitted',{score,metrics}); },
      say(key, ended) {
        const clip = clips[key];
        const duration = Math.round(1000*clip.duration);
        log('voice-request',{key, duration});
        clip.currentTime = 0;
        clip.onplaying = () => log('voice-start',{key});
        clip.onended = () => {
          if (off.signal.aborted) return;
          log('voice-end',{key});
          ended();
        };
        clip.play().catch(e => fail('播放失败 ' + e.message));
      },
      noise(duration, gapStart, gapMs) {
        log('noise',{duration, gapStart, gapMs});
        sources.add(noise(duration, gapStart, gapMs, tone));
      }
    };
    current = () => end('aborted', {metrics:grade().metrics});
    on(document,'visibilitychange', () => log(document.hidden ? 'hidden' : 'visible'));
    on(window,'blur', () => log('blur'));
    on(window,'focus', () => log('focus'));
    on(window,'error', e => fail(e.message));
    on(root,'pointerdown', e => log('pointer',{x:e.clientX, y:e.clientY,
      target:e.target.closest('[data-action]')?.dataset.action ?? e.target.tagName}));
    on(root,'keydown', e => log('key',{key:e.key}));
    log('start');
    try {
      grade = task.mount(c);
      const draw = () => {
        const left = Math.ceil(Math.max(0,limit-now())/1000);
        $('time').textContent = String(Math.floor(left/60)).padStart(2,'0')+':'+String(left%60).padStart(2,'0');
      };
      draw();
      c.every(200,draw);
      c.after(limit-now(), () => end('elapsed',grade()));
    } catch(e) { fail(e.message); }
  }

  function download(list) {
    const url = URL.createObjectURL(new Blob([JSON.stringify(list, null, 2)], {type:'application/json'}));
    const a = document.createElement('a');
    a.href = url;
    a.download = 'fairy-lab-' + (list.length === 1 ? list[0].task + '-' : '') + Date.now() + '.json';
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }
  $('control').onclick = () => { hard = false; home(); };
  $('challenge').onclick = () => { hard = true; home(); };
  $('seed').onchange = home;
  $('random').onclick = () => { $('seed').value = Math.floor(Math.random()*1000000); home(); };
  $('start').onclick = async () => {
    if (!$('seed').reportValidity()) return;
    $('start').disabled = true;
    try {
      if (task.audio) await prepareAudio();
      run();
    } catch (e) { $('notice').textContent = '音频初始化失败。' + e.message; }
    finally { $('start').disabled = false; }
  };
  $('copy').onclick = async () => {
    try {
      await navigator.clipboard.writeText(prompt());
      $('notice').textContent = '已复制。可以把提示词交给操作端。';
    } catch { $('notice').textContent = prompt(); }
  };
  $('checkSound').onclick = async () => {
    try {
      await prepareAudio();
      noise(1500,560,380,random('check'));
      $('notice').textContent = '试听为一段中间短暂停顿的风声。';
    } catch(e) { $('notice').textContent = '音频检查失败。' + e.message; }
  };
  $('abort').onclick = () => current();
  $('back').onclick = home;
  $('export').onclick = () => download(records);
  $('saveOne').onclick = () => download([shown]);
  home();
})();
