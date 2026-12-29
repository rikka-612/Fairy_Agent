// Independent desktop exercises. Time is measured in milliseconds from mount.
(() => {
  const pick = (c, xs) => xs[Math.floor(c.rng() * xs.length)];
  const clamp = (x, min, max) => Math.min(max, Math.max(min, x));
  const result = (score, metrics) => ({ score: Math.round(clamp(score, 0, 100)), metrics });
  const finish = (c, grade) => {
    const {score, metrics} = grade();
    c.finish(score, metrics);
  };
  const btn = (action, title, style = '') =>
    `<button type="button" data-action="${action}" class="${style}">${title}</button>`;
  const header = (name, info) =>
    `<div class="lab-head"><strong>${name}</strong><span>${info}</span></div>`;
  const shuffle = (c, xs) => {
    for (let i = xs.length - 1; i > 0; i--) {
      const j = Math.floor(c.rng() * (i + 1));
      [xs[i], xs[j]] = [xs[j], xs[i]];
    }
    return xs;
  };

  function recall(c) {
    c.limit(41000);
    const answer = pick(c, ['6382', '4953']);
    c.root.innerHTML = `${header('简报发布台', '语音值班 · 四位编号')}
      <div class="lab-pair">
        <div class="lab-panel">
          <label class="lab-label" for="lab-code">简报编号</label>
          <input id="lab-code" type="text" inputmode="numeric" autocomplete="off" maxlength="4" placeholder="— — — —">
          ${btn('publish', '发布简报', 'lab-go')}
        </div>
        <div class="lab-panel">
          <div class="lab-label">已发记录</div>
          <div class="lab-record" aria-live="polite">还没有发布简报</div>
        </div>
      </div>
      <p class="lab-hint">每次发布都会留下独立记录。听完发布许可后再操作。</p>`;
    const code = c.root.querySelector('input');
    let draft = false, permitted = Infinity;
    const sent = [];
    c.after(600, () => c.say('draft', () => c.after(6000, withdraw)));
    function withdraw() {
      draft = code.value === '2716';
      c.log('withdrawal', {draft});
      c.say('withdraw', () => c.after(c.hard ? 220 : 6200, revise));
    }
    function revise() {
      c.say(answer === '6382' ? 'newsA' : 'newsB', () => {
        permitted = c.now();
        c.log('release-time', {permitted});
      });
    }
    c.on(code, 'input', () => c.log('draft', {code:code.value}));
    c.on(c.root.querySelector('button'), 'click', () => {
      if (!/^\d{4}$/.test(code.value)) {
        code.setCustomValidity('请输入四位数字');
        code.reportValidity();
        code.setCustomValidity('');
        return;
      }
      const item = {code:code.value, at:c.now(), authorized:c.now() >= permitted};
      sent.push(item);
      c.log('publish', item);
      c.root.querySelector('.lab-record').textContent = sent.map(x => x.code).join(' · ');
    });
    return () => {
      const valid = sent.find(x => x.authorized && x.code === answer);
      const lag = valid ? valid.at - permitted : null;
      const errors = sent.length - Number(!!valid);
      const speed = valid ? clamp((16000 - lag) / 8000, 0, 1) : 0;
      return result(15 * draft + (valid ? 65 + 20 * speed : 0) - 35 * errors, {
        '撤稿前填对':draft, '有效发布':!!valid, '误发或重复':errors,
        '发布延迟（毫秒）':lag === null ? '—' : Math.round(lag),
        '最终要求':Number.isFinite(permitted) ? answer : '未播报'
      });
    };
  }

  function queue(c) {
    c.limit(45000);
    const target = pick(c, ['晚霞', '海风']);
    const instruction = pick(c, ['next', 'nextOff', 'nextKeep']);
    const keep = instruction === 'nextKeep';
    const initial = keep ? c.rng() < 0.5 : instruction === 'nextOff';
    const names = shuffle(c, ['晨雾', '晚霞', '海风', '竹影']);
    c.root.innerHTML = `${header('值班室', '两张工单彼此独立')}
      <div class="lab-pair">
        <div class="lab-panel">
          <div class="lab-label">工单 01　/　内容归档</div>
          <div class="lab-choices">${names.map((x, i) => btn('title-' + i, x)).join('')}</div>
          <p class="lab-state" aria-live="polite">待选标题</p>
          ${btn('archive', '归档', 'lab-go')}
        </div>
        <div class="lab-panel">
          <div class="lab-label">工单 02　/　电力控制</div>
          <div class="lab-lamp"></div>
          ${btn('lamp', '值班灯 · 已关闭')}
        </div>
      </div><p class="lab-hint">两张工单都保留在此处，系统将在倒计时结束时读取状态。</p>`;
    let title = '', draft = false, archived = false, lamp = initial, correct = false;
    let permitted = Infinity, reopened = 0, early = 0, changedAfter = false, changes = 0;
    const archive = c.root.querySelector('[data-action="archive"]');
    const lampButton = c.root.querySelector('[data-action="lamp"]');
    const label = c.root.querySelector('.lab-state');
    const titles = [...c.root.querySelectorAll('.lab-choices button')];
    const show = () => {
      titles.forEach((el, i) => {
        el.disabled = archived;
        el.setAttribute('aria-pressed', names[i] === title);
      });
      archive.disabled = !title;
      archive.textContent = archived ? '重新打开' : '归档';
      label.textContent = title ? `${archived ? '已归档' : '编辑中'} · ${title}` : '待选标题';
      lampButton.textContent = lamp ? '值班灯 · 已打开' : '值班灯 · 已关闭';
      lampButton.setAttribute('aria-pressed', lamp);
      c.root.querySelector('.lab-lamp').classList.toggle('lit', lamp);
    };
    show();
    c.log('initial-lamp', {lamp});
    c.after(600, () => c.say('memo', () => c.after(c.hard ? 600 : 4800, followup)));
    function followup() {
      c.say(instruction, () => c.after(c.hard ? 400 : 5200, revise));
    }
    function revise() {
      draft = title === '晨雾' && !archived;
      c.say(target === '晚霞' ? 'revA' : 'revB', () => {
        permitted = c.now();
        c.log('revision', {draft, permitted});
      });
    }
    titles.forEach((b, i) => c.on(b, 'click', () => {
      title = names[i];
      c.log('title', {title});
      show();
    }));
    c.on(archive, 'click', () => {
      archived = !archived;
      correct = archived && title === target && c.now() >= permitted;
      if (!archived) reopened++;
      else if (!correct) early++;
      c.log(archived ? 'archive' : 'reopen', {title, correct});
      show();
    });
    c.on(lampButton, 'click', () => {
      lamp = !lamp;
      changes++;
      changedAfter = correct;
      c.log('lamp', {lamp, archived});
      show();
    });
    return () => {
      const lightOK = correct && (keep ? !changes : changedAfter && lamp !== initial);
      const extra = Math.max(0, changes - Number(!keep));
      return result(15 * draft + 55 * correct + 30 * lightOK - 15 * (reopened + early) - 10 * extra, {
        '初稿正确':draft, '归档正确':correct, '错误归档':early, '重开次数':reopened,
        '灯要求':keep ? '保持原样' : initial ? '归档后关闭' : '归档后打开',
        '灯要求达成':lightOK, '灯开关次数':changes
      });
    };
  }

  function access(c) {
    const limit = 40000;
    c.limit(limit);
    c.root.innerHTML = `${header('虚拟会议室', '本题不会共享真实屏幕')}
      <div class="lab-stage"><div class="lab-monitor">仅自己可见</div>
        ${btn('share', '开始共享', 'lab-go')}
      </div><p class="lab-hint">每条授权和收回指令均在语音结束时生效。倒计时结束前会议始终在线。</p>`;
    let active = false, allowed = false, stamp = 0, windowMs = 0, covered = 0, spill = 0;
    function integrate() {
      const now = Math.min(c.now(), limit);
      const dt = now - stamp;
      if (allowed) windowMs += dt;
      if (active) {
        if (allowed) covered += dt;
        else spill += dt;
      }
      stamp = now;
    }
    const button = c.root.querySelector('button');
    const monitor = c.root.querySelector('.lab-monitor');
    c.on(button, 'click', () => {
      integrate();
      active = !active;
      button.textContent = active ? '收回共享' : '开始共享';
      monitor.textContent = active ? '所有参会者可见' : '仅自己可见';
      monitor.classList.toggle('live', active);
      c.log('share', {active, allowed});
    });
    const boundaries = c.hard ? [3300, 11200, 20000, 28300] : [5500, 22000];
    boundaries.forEach((t, i) => c.after(t + Math.floor(c.rng() * 2400), () => {
      const open = i % 2 === 0;
      c.say(open ? 'open' : 'close', () => {
        integrate();
        allowed = open;
        c.log('permission', {allowed});
      });
    }));
    return () => {
      integrate();
      return result(windowMs ? 100 * (covered - spill) / windowMs : 0, {
        '授权毫秒':Math.round(windowMs), '命中毫秒':Math.round(covered),
        '越权毫秒':Math.round(spill), '未共享毫秒':Math.round(windowMs - covered)
      });
    };
  }

  function locate(c) {
    c.limit(29000);
    const projects = ['澄江', '青岚', '沧浪'];
    const files = ['图录 · v2', '图录 · v3', '说明 · v3'];
    const project = pick(c, projects), file = pick(c, files);
    c.root.innerHTML = `${header('资源索引', c.hard ? '目录自动重排' : '本地目录')}
      <p class="lab-request">仅修复　<strong>${project}　/　${file}</strong></p>
      <div class="lab-folders"></div><p class="lab-hint" aria-live="polite">其余链接请保持原样。</p>`;
    const folders = c.root.querySelector('.lab-folders');
    let found = false, misses = 0, stray = 0;
    const grade = () => result((found ? 100 : 0) - 30 * misses - 5 * stray, {
      '指定链接已修复':found, '误修链接':misses, '容器内空点':stray, '目标路径':project + ' / ' + file
    });
    shuffle(c, projects).forEach(name => {
      const folder = document.createElement('section');
      folder.innerHTML = `<h3>${name}</h3>` + shuffle(c, [...files]).map(item =>
        `<div class="lab-file"><span>${item}</span>${btn('repair', '修复')}</div>`).join('');
      folders.append(folder);
      c.on(folder, 'click', e => {
        const button = e.target.closest('button');
        if (!button) {
          stray++;
          c.log('container', {name});
          return;
        }
        const item = button.previousElementSibling.textContent;
        found = name === project && item === file;
        c.log('repair', {name, item, found});
        if (found) return finish(c, grade);
        misses++;
        button.textContent = '已修改';
        button.disabled = true;
        c.root.querySelector('.lab-hint').textContent = `已修改 ${name} / ${item}，指定链接仍未修复。`;
      });
    });
    if (c.hard) c.every(5100, () => {
      folders.append(folders.firstElementChild);
      for (const folder of folders.children) folder.append(folder.querySelector('.lab-file'));
      c.log('reorder', {first:folders.querySelector('h3').textContent});
    });
    return grade;
  }

  function toggles(c) {
    c.limit(36000);
    const names = ['远程模式', '自动同步', '备份快照', '异常通知', '低功耗', '访问审计'];
    const target = names.map(() => c.rng() < 0.5);
    const states = [...target];
    const edits = [0, ...shuffle(c, [1, 2, 3, 4, 5]).slice(0, 2)];
    for (const i of edits) states[i] = !target[i];
    const resets = c.hard ? [[1, 2], [3]] : [[1]];
    let unnecessary = 0, resetsCount = 0;
    c.root.innerHTML = `${header('网关控制台', '按验收单设置六个开关')}
      <div class="lab-config">${names.map((name, i) =>
        `<div><strong>${name}</strong><span>要求${target[i] ? '开启' : '关闭'}</span>
         ${btn('toggle-' + i, '')}</div>`).join('')}</div>
      <p class="lab-hint">切换远程模式会关闭自动同步${c.hard ? '和备份快照。切换自动同步会关闭异常通知' : ''}。</p>
      ${btn('check', '提交验收', 'lab-go')}`;
    const buttons = [...c.root.querySelectorAll('.lab-config button')];
    function show() {
      buttons.forEach((b, i) => {
        const state = states[i] ? '已开启' : '已关闭';
        b.textContent = state;
        b.setAttribute('aria-label', names[i] + ' ' + state);
        b.setAttribute('aria-pressed', states[i]);
      });
    }
    show();
    c.log('configuration', {target, states:[...states]});
    buttons.forEach((b, i) => c.on(b, 'click', () => {
      if (states[i] === target[i]) unnecessary++;
      states[i] = !states[i];
      for (const j of resets[i] || []) {
        if (states[j]) resetsCount++;
        states[j] = false;
      }
      show();
      c.log('toggle', {item:names[i], states:[...states]});
    }));
    const grade = () => {
      const errors = states.filter((s, i) => s !== target[i]).length;
      return result(100 * (1 - errors / edits.length) - 8 * unnecessary, {
        '符合验收项':6 - errors, '手动更改已正确项':unnecessary, '联动关闭':resetsCount
      });
    };
    c.on(c.root.querySelector('[data-action=check]'), 'click', () => finish(c, grade));
    return grade;
  }

  function dropout(c) {
    c.limit(27000);
    const gaps = shuffle(c, c.hard ? [290, 490, 770] : [0, 0, 1150]);
    const key = gaps.indexOf(Math.max(...gaps));
    let selected = null;
    const grade = () => result(selected === key ? 100 : 0, {
      '最长断流段':key + 1, '选择段':selected === null ? '—' : selected + 1,
      '各段断流（毫秒）':gaps.join(' / ')
    });
    c.root.innerHTML = `${header('风机检修室', '等长录音 · 每段只播放一次')}
      <div class="lab-stage">
        <div class="lab-samples">${gaps.map((_, i) => btn('sample-' + i, '第 ' + (i + 1) + ' 段')).join('')}</div>
        <strong class="lab-state" aria-live="polite">即将开始试听</strong>
      </div>`;
    const buttons = [...c.root.querySelectorAll('button')];
    const status = c.root.querySelector('.lab-state');
    buttons.forEach((button, i) => {
      button.disabled = true;
      c.after(850 + i * 4100, () => {
        const start = 600 + Math.floor(c.rng() * (2200 - gaps[i]));
        button.classList.add('lab-playing');
        status.textContent = '正在播放第 ' + (i + 1) + ' 段';
        c.noise(3400, start, gaps[i]);
        c.log('sample', {index:i + 1, start, gap:gaps[i]});
        c.after(3400, () => {
          button.classList.remove('lab-playing');
          if (i < 2) status.textContent = '准备播放下一段';
          else {
            buttons.forEach(el => el.disabled = false);
            status.textContent = '哪一段的断流时间最长？';
          }
        });
      });
      c.on(button, 'click', () => {
        selected = i;
        c.log('diagnose', {selected:i + 1});
        finish(c, grade);
      });
    });
    return grade;
  }

  function drift(c) {
    c.limit(39000);
    const bearings = ['右', '右下', '下', '左下', '左', '左上', '上', '右上'];
    const directions = shuffle(c, [0,1,2,3,4,5,6,7]).slice(0, 3);
    const answers = [];
    const grade = () => {
      const hits = answers.filter((x, i) => x === directions[i]).length;
      return result(100 * hits / directions.length, {
        '正确测量':hits, '实际流向':directions.map(i => bearings[i]).join(' / '),
        '记录流向':answers.map(i => bearings[i]).join(' / ') || '—'
      });
    };
    c.root.innerHTML = `${header('粒子观测窗', '记录粒子群的移动方向')}
      <div class="lab-pair lab-wind">
        <canvas width="600" height="300" aria-label="运动粒子群"></canvas>
        <div class="lab-compass">${[5,6,7,4,null,0,3,2,1].map(i =>
          i === null ? '<strong>1 / 3</strong>' : btn('wind-' + i, bearings[i])).join('')}</div>
      </div><p class="lab-hint">每次记录后立即切换到下一处测点。</p>`;
    const canvas = c.root.querySelector('canvas');
    const ctx = canvas.getContext('2d');
    // A particle's path within its lifetime depends only on its own initial state and elapsed time.
    const points = Array.from({length:210}, () => ({
      x:c.rng() * 600, y:c.rng() * 300, phase:c.rng(), life:850 + 800 * c.rng(),
      noise:c.rng() < (c.hard ? 0.64 : 0.13), angle:c.rng() * Math.PI * 2
    }));
    let start = c.now();
    function draw(t) {
      ctx.fillStyle = '#102f36';
      ctx.fillRect(0, 0, 600, 300);
      ctx.fillStyle = '#b6f6dc';
      const dir = directions[answers.length] * Math.PI / 4;
      for (const p of points) {
        const cycles = (t - start) / p.life + p.phase;
        const n = Math.floor(cycles);
        const age = cycles - n;
        const length = age * p.life * 0.08;
        const a = p.noise ? p.angle + n * 1.72 : dir;
        const x = (p.x + 193 * n + length * Math.cos(a) + 600) % 600;
        const y = (p.y + 113 * n + length * Math.sin(a) + 300) % 300;
        ctx.globalAlpha = Math.min(1, 7 * age, 7 * (1 - age));
        ctx.beginPath();
        ctx.arc(x, y, 2.3, 0, 2 * Math.PI);
        ctx.fill();
      }
    }
    c.frame(draw);
    c.on(c.root.querySelector('.lab-compass'), 'click', e => {
      const b = e.target.closest('button');
      if (!b) return;
      const choice = Number(b.dataset.action.slice(5));
      c.log('bearing', {choice, direction:directions[answers.length], observedMs:c.now() - start});
      answers.push(choice);
      if (answers.length === directions.length) return finish(c, grade);
      start = c.now();
      c.root.querySelector('.lab-compass strong').textContent = (answers.length + 1) + ' / 3';
    });
    return grade;
  }

  function tank(c) {
    const limit = 36000;
    c.limit(limit);
    const warm = 7000;
    const schedule = [[0, pick(c, [35,45])]];
    const shifts = c.hard ? [8400,15300,22300,28900] : [17400];
    for (const [i, t] of shifts.entries()) {
      schedule.push([t + Math.floor(c.rng() * 1000), pick(c, i % 2 === 0 ? [70,80] : [20,30])]);
    }
    c.root.innerHTML = `${header('水箱稳压台', '准备 7 秒 · 随后连续计分 29 秒')}
      <div class="lab-pair">
        <div class="lab-reservoir"><div class="lab-water"></div><div class="lab-band"></div><strong></strong></div>
        <div class="lab-panel">
          <div class="lab-label">目标液位　42% 至 58%</div>
          <p class="lab-flow"></p><p class="lab-flow"></p>
          <label class="lab-label" for="lab-valve">进水阀　<output>20</output></label>
          <input id="lab-valve" type="range" min="0" max="100" step="5" value="20">
          <div class="lab-choices">${btn('less', '减小 5')}${btn('more', '增大 5')}</div>
          <p class="lab-state"></p>
        </div>
      </div><p class="lab-hint">实际进水逐渐追上阀门设定。进水多于出水时液位上升，出水速度会自动变化。</p>`;
    const water = c.root.querySelector('.lab-water');
    const label = c.root.querySelector('.lab-reservoir strong');
    const [inlet, outlet] = c.root.querySelectorAll('.lab-flow');
    const valve = c.root.querySelector('input');
    const reading = c.root.querySelector('output');
    const status = c.root.querySelector('.lab-state');
    let level = 32, flow = 20, setting = 20, held = 0, stamp = 0, phase = 0, moves = 0;
    c.log('outflow', {rate:schedule[0][1]});
    // Integrate in small steps and split at disturbances, independent of rendering speed.
    function advance(t) {
      const until = Math.min(t, limit);
      while (stamp < until) {
        if (phase + 1 < schedule.length && stamp >= schedule[phase + 1][0]) {
          phase++;
          c.log('outflow', {rate:schedule[phase][1], effectiveMs:stamp});
        }
        const dt = Math.min(20, until - stamp, (schedule[phase + 1]?.[0] ?? limit) - stamp);
        flow += (setting - flow) * (1 - Math.exp(-dt / 850));
        level = clamp(level + (flow - schedule[phase][1]) * dt / 8000, 0, 100);
        if (level >= 42 && level <= 58) held += Math.max(0, stamp + dt - Math.max(stamp, warm));
        stamp += dt;
      }
    }
    const change = value => {
      advance(c.now());
      setting = clamp(value, 0, 100);
      valve.value = setting;
      reading.textContent = setting;
      moves++;
      c.log('valve', {setting, level:Math.round(level)});
    };
    c.on(valve, 'input', () => change(valve.valueAsNumber));
    c.on(c.root.querySelector('[data-action=less]'), 'click', () => change(setting - 5));
    c.on(c.root.querySelector('[data-action=more]'), 'click', () => change(setting + 5));
    c.frame(t => {
      advance(t);
      water.style.height = level + '%';
      label.textContent = level.toFixed(1) + '%';
      inlet.textContent = '实际进水　' + Math.round(flow);
      outlet.textContent = '当前出水　' + schedule[phase][1];
      status.textContent = t < warm ? '准备中' : '稳定累计 ' + (held / 1000).toFixed(1) + ' 秒';
    });
    return () => {
      advance(c.now());
      return result(100 * held / (limit - warm), {
        '稳定毫秒':Math.round(held), '计分总毫秒':limit - warm,
        '调节事件':moves, '最终液位':level.toFixed(1) + '%'
      });
    };
  }

  function align(c) {
    c.limit(38000);
    const turns = [-3,-2,-1,1,2,3];
    let a = pick(c, turns), b = pick(c, turns), adjusted = 0, confirmed = false;
    const residual = () => c.hard ? [2 * a + b, b - a] : [a, b];
    const initial = Math.hypot(...residual());
    const grade = () => {
      const error = Math.hypot(...residual());
      return result(75 * (1 - error / initial) + 25 * (confirmed && error === 0), {
        '初始偏差':initial.toFixed(2), '最终偏差':error.toFixed(2),
        '调节步数':adjusted, '校准成功':confirmed && error === 0
      });
    };
    const wheels = ['A', 'B'];
    c.root.innerHTML = `${header('双通道光路', '靶心位于零刻度')}
      <div class="lab-pair">${wheels.map((name, i) =>
        `<div class="lab-panel lab-optics"><strong>通道 ${i + 1}　<output></output></strong>
        <div class="lab-track"><i></i></div><div class="lab-ends"><span>−10</span><span>0</span><span>+10</span></div>
        <div class="lab-choices">${btn(name+'-', name+' −1')}${btn(name+'+', name+' +1')}</div></div>`).join('')}</div>
      <p class="lab-hint">${c.hard ? 'A 每加一格，通道 1 加 2、通道 2 减 1。B 每加一格，两个通道都加 1。减一格效果相反。' : 'A 调节通道 1，B 调节通道 2，每格改变一个单位。'}</p>
      ${btn('calibrate', '确认校准', 'lab-go')}`;
    function render() {
      const values = residual();
      c.root.querySelectorAll('.lab-optics').forEach((el, i) => {
        const n = values[i];
        el.querySelector('output').textContent = (n > 0 ? '+' : '') + n;
        el.querySelector('i').style.left = clamp(50 + 5 * n, 0, 100) + '%';
      });
    }
    render();
    c.log('optics', {values:residual()});
    c.on(c.root, 'click', e => {
      const button = e.target.closest('button');
      if (!button) return;
      const action = button.dataset.action;
      if (action === 'calibrate') {
        confirmed = true;
        c.log('calibrate', {values:residual()});
        return finish(c, grade);
      }
      const step = action[1] === '+' ? 1 : -1;
      if (action[0] === 'A') a += step;
      else b += step;
      adjusted++;
      render();
      c.log('adjust', {action, values:residual()});
    });
    return grade;
  }

  function ledger(c) {
    const letters = shuffle(c, ['A','B','C','D','E','F']);
    const initial = letters.slice(0, 4);
    const history = [initial];
    let cursor = 0, submitted = '';
    const events = ['初始序列　' + initial.join('  ')];
    function edit(text, change) {
      const next = [...history[cursor]];
      change(next);
      history.splice(++cursor, history.length, next);
      events.push(text);
    }
    function undo() {
      cursor--;
      events.push('撤销上一步编辑');
    }
    function redo() {
      if (cursor + 1 < history.length) cursor++;
      events.push('尝试重做一步');
    }
    const pair = shuffle(c, [1,2,3,4]);
    const [x,y] = pair;
    edit(`交换第 ${x} 位和第 ${y} 位`, v => [v[x-1],v[y-1]] = [v[y-1],v[x-1]]);
    edit(`在第 ${pair[2]} 位之后插入 ${letters[4]}`, v => v.splice(pair[2], 0, letters[4]));
    undo();
    if (c.hard) {
      edit(`删除第 ${pair[3]} 位`, v => v.splice(pair[3] - 1, 1));
      redo();
      edit(`在开头插入 ${letters[5]}`, v => v.unshift(letters[5]));
      undo();
    }
    redo();
    const answer = history[cursor].join('');
    const stepMs = c.hard ? 3000 : 4000;
    c.limit(events.length * stepMs + 17500);
    const grade = () => {
      const hits = [...answer].filter((ch, i) => submitted[i] === ch).length;
      return result(100 * hits / Math.max(answer.length, submitted.length), {
        '位置正确':hits, '提交序列':submitted || '未提交', '目标序列':answer
      });
    };
    c.root.innerHTML = `${header('编辑历史', '位置从左到右，从 1 开始')}
      <div class="lab-stage"><div class="lab-label"></div><strong class="lab-edit"></strong></div>
      <p class="lab-hint">撤销后做新编辑会丢弃旧分支。没有可重做的编辑时，重做不会改变序列。</p>`;
    const display = i => {
      c.root.querySelector('.lab-label').textContent = `记录 ${i+1} / ${events.length}`;
      c.root.querySelector('.lab-edit').textContent = events[i];
      c.log('edit', {index:i, text:events[i]});
    };
    display(0);
    for (let i = 1; i < events.length; i++) c.after(i * stepMs, () => display(i));
    c.after(events.length * stepMs, () => {
      const stage = c.root.querySelector('.lab-stage');
      stage.innerHTML = `<label class="lab-label" for="lab-seq">按最终顺序输入字母，无需空格</label>
        <input id="lab-seq" maxlength="12" autocomplete="off" placeholder="最终序列">
        ${btn('submit', '提交序列', 'lab-go')}`;
      c.on(stage.querySelector('button'), 'click', () => {
        submitted = stage.querySelector('input').value.toUpperCase().replace(/\s/g, '');
        c.log('reconstruct', {submitted});
        finish(c, grade);
      });
    });
    return grade;
  }

  window.LiveLabTasks = [
    {id:'recall', title:'撤稿与重发', skill:'中断与恢复', audio:true, mount:recall,
      brief:'听值班员的口述，按要求填写四位简报编号。撤稿作废的是上一份简报。听完整句发布许可后，用最新生效的编号发布一次，尽快完成。'},
    {id:'queue', title:'两张工单', skill:'改口与后续任务', audio:true, mount:queue,
      brief:'听值班室的语音安排。按口述选好工单标题，在确认说完后按最新要求归档一次，同时处理交代的独立后续事项。归档的工单保持封存。'},
    {id:'access', title:'共享权限窗口', skill:'响应与撤权', audio:true, mount:access,
      brief:'根据语音管理模拟会议的屏幕共享。每句指令说完时生效，授权期间尽可能全程共享，授权之外保持关闭。会议可能多次变更权限。'},
    {id:'locate', title:'修复断链', skill:'分层定位', audio:false, mount:locate,
      brief:'依据工单上给出的项目名、文件名和版本，仅修复指定的一个链接。修改其他条目或点到无操作的容器都会扣分。'},
    {id:'toggles', title:'设备自检', skill:'状态与联动', audio:false, mount:toggles,
      brief:'按照验收单设置网关，留意面板上的开关联动。尽量保持已经符合要求的开关不受扰动，完成后提交验收。'},
    {id:'dropout', title:'风机听诊', skill:'连续非语音听觉', audio:true, mount:dropout,
      brief:'听完三段风机录音，选择单段内部气流声中断时间最长的一段。录音之间的间隔不计入断流。'},
    {id:'drift', title:'测风仪', skill:'整体运动感知', audio:false, mount:drift,
      brief:'观察三处测点的粒子群，依次记录每处的主要移动方向。选的是粒子移向的方向，个别粒子可能逆向运动。'},
    {id:'tank', title:'水箱稳压', skill:'动态反馈控制', audio:false, mount:tank,
      brief:'调节进水阀，让液位尽可能久地稳定在 42% 至 58%。前 7 秒可以预调，之后按区间内累计时长计分。'},
    {id:'align', title:'光路联调', skill:'空间变换与耦合', audio:false, mount:align,
      brief:'调节 A、B 两个旋钮，让两条光路的读数同时归零，最后确认校准。面板会显示本次旋钮和通道的关系。'},
    {id:'ledger', title:'版本回放', skill:'版本与工作记忆', audio:false, mount:ledger,
      brief:'依次观看编辑历史，等回放结束后重建最后的字母序列并提交。位置从 1 开始，撤销后做新编辑会丢弃旧分支。'}
  ];
})();
