// InfraPulse dashboard: vanilla JavaScript, no dependencies.
// All dynamic text is passed through esc() before it reaches innerHTML.
'use strict';

(() => {
  // ------------------------------------------------------------ helpers
  const $ = (sel, root = document) => root.querySelector(sel);
  const $$ = (sel, root = document) => Array.from(root.querySelectorAll(sel));
  const ESC = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' };
  const esc = (v) => String(v ?? '').replace(/[&<>"']/g, (c) => ESC[c]);

  const fmt = {
    bytes(b) {
      if (b == null || isNaN(b)) return '–';
      const u = ['B', 'KB', 'MB', 'GB', 'TB'];
      let i = 0;
      let v = Math.max(0, Number(b));
      while (v >= 1024 && i < u.length - 1) { v /= 1024; i++; }
      return `${v.toFixed(i === 0 ? 0 : v < 10 ? 2 : 1)} ${u[i]}`;
    },
    rate(bps) { return bps == null ? '–' : `${fmt.bytes(bps)}/s`; },
    pct(v) { return v == null || isNaN(v) ? '–' : `${Number(v).toFixed(1)}%`; },
    num(v, d = 2) { return v == null ? '–' : Number(v).toFixed(d); },
    dur(s) {
      if (s == null) return '–';
      const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60);
      if (d) return `${d}d ${h}h ${m}m`;
      if (h) return `${h}h ${m}m`;
      return `${m}m`;
    },
    time(ts) { return ts ? new Date(ts * 1000).toLocaleString() : '–'; },
    ago(ts) {
      if (!ts) return '–';
      const s = Math.max(0, Date.now() / 1000 - ts);
      if (s < 60) return 'just now';
      if (s < 3600) return `${Math.floor(s / 60)} min ago`;
      if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
      return `${Math.floor(s / 86400)} d ago`;
    },
    cores(v) { return v == null ? '–' : `${Number(v).toFixed(v < 1 ? 2 : 1)} cores`; },
  };

  const level = (v, warn, crit) => (v >= crit ? 'crit' : v >= warn ? 'warn' : '');
  const applyBars = (root) => $$('[data-w]', root).forEach((e) => { e.style.width = `${Math.min(100, Math.max(0, Number(e.dataset.w)))}%`; });
  const bar = (pct, cls = '', thin = false) => `<div class="bar${thin ? ' thin' : ''}"><span class="${cls}" data-w="${Number(pct) || 0}"></span></div>`;
  const pill = (text, cls = '') => `<span class="pill ${cls}">${esc(text)}</span>`;

  const STATE_PILL = {
    running: 'ok', healthy: 'ok', suitable: 'ok',
    starting: 'info', stopped: '', unknown: '', not_installed: '',
    warning: 'warn', limited: 'warn',
    failed: 'crit', critical: 'crit', not_recommended: 'crit',
  };
  const label = (s) => String(s || '').replace(/_/g, ' ');

  // ------------------------------------------------------------ API
  class AuthError extends Error {}

  async function api(path, opts = {}) {
    const init = { method: opts.method || 'GET', credentials: 'same-origin', headers: { Accept: 'application/json' } };
    if (init.method !== 'GET') init.headers['X-InfraPulse-CSRF'] = '1';
    if (opts.body !== undefined) {
      init.headers['Content-Type'] = 'application/json';
      init.body = JSON.stringify(opts.body);
    }
    const res = await fetch(path, init);
    let data = null;
    try { data = await res.json(); } catch (_) { /* empty body */ }
    if (res.status === 401 && !opts.noRedirect) {
      showLogin();
      throw new AuthError('Your session has ended. Please sign in again.');
    }
    if (!res.ok) throw new Error((data && data.error) || `Request failed (HTTP ${res.status})`);
    return data;
  }

  // ------------------------------------------------------------ app state
  const state = {
    page: null,
    timers: [],
    headerTimer: null,
    range: '1h',
    proc: { key: 'cpu_pct', desc: true, filter: '', data: [] },
    svc: { filter: '', state: 'all', data: null },
    thresholds: null,
  };

  function every(fn, ms) {
    const id = setInterval(() => { if (!document.hidden) fn().catch(softError); }, ms);
    state.timers.push(id);
  }
  function clearTimers() { state.timers.forEach(clearInterval); state.timers = []; }
  function stamp() { $('#updated').textContent = `Updated ${new Date().toLocaleTimeString()}`; }
  function softError(err) {
    if (err instanceof AuthError) return;
    $('#updated').textContent = `Refresh failed: ${err.message}`;
  }
  function showError(root, err) {
    if (err instanceof AuthError) return;
    root.innerHTML = `<div class="notice crit">${esc(err.message)}</div>`;
  }

  // ------------------------------------------------------------ login / shell
  function showLogin(message) {
    clearTimers();
    if (state.headerTimer) { clearInterval(state.headerTimer); state.headerTimer = null; }
    $('#boot').classList.add('hidden');
    $('#app-view').classList.add('hidden');
    $('#login-view').classList.remove('hidden');
    $('#login-error').textContent = message || '';
    const pw = $('#login-form input[name=password]');
    pw.value = '';
    pw.focus();
  }

  function showApp() {
    $('#boot').classList.add('hidden');
    $('#login-view').classList.add('hidden');
    $('#app-view').classList.remove('hidden');
    refreshHeader().catch(softError);
    if (!state.headerTimer) {
      state.headerTimer = setInterval(() => { if (!document.hidden) refreshHeader().catch(softError); }, 30000);
    }
    route();
  }

  async function refreshHeader(data) {
    const d = data || (await api('/api/overview'));
    state.thresholds = d.thresholds;
    $('#host-label').textContent = `${d.host.hostname} · ${d.host.os}`;
    const h = d.health.status;
    const p = $('#health-pill');
    p.className = `pill ${STATE_PILL[h] || ''}`;
    p.textContent = h === 'healthy' ? 'Healthy' : h === 'starting' ? 'Starting' : `${label(h)} (${d.health.critical + d.health.warning})`;
    return d;
  }

  $('#login-form').addEventListener('submit', async (ev) => {
    ev.preventDefault();
    const f = ev.target;
    const btn = $('button', f);
    btn.disabled = true;
    $('#login-error').textContent = '';
    try {
      await api('/api/auth/login', {
        method: 'POST',
        noRedirect: true,
        body: { username: f.username.value, password: f.password.value },
      });
      f.password.value = '';
      showApp();
    } catch (e) {
      $('#login-error').textContent = e.message === 'authentication required' ? 'Incorrect username or password.' : e.message;
    } finally {
      btn.disabled = false;
    }
  });

  $('#logout').addEventListener('click', async () => {
    try { await api('/api/auth/logout', { method: 'POST', noRedirect: true }); } catch (_) { /* ignore */ }
    showLogin('Signed out.');
  });

  $('#nav-toggle').addEventListener('click', () => {
    const open = $('#nav').classList.toggle('open');
    $('#nav-toggle').setAttribute('aria-expanded', String(open));
  });

  // ------------------------------------------------------------ charts
  function niceMax(v) {
    if (!(v > 0)) return 1;
    const mag = Math.pow(10, Math.floor(Math.log10(v)));
    const n = v / mag;
    return (n <= 1 ? 1 : n <= 2 ? 2 : n <= 5 ? 5 : 10) * mag;
  }

  function timeLabel(t, long) {
    const d = new Date(t * 1000);
    return long
      ? d.toLocaleDateString(undefined, { month: 'short', day: 'numeric' })
      : d.toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' });
  }

  /** Draw a simple SVG line chart. series: [{label, color, points: [[t, v], ...]}] */
  function renderChart(el, cfg) {
    const W = 640, H = 210, L = 56, R = 12, T = 10, B = 24;
    const pts = cfg.series.flatMap((s) => s.points);
    if (!pts.length) {
      el.innerHTML = `<h3>${esc(cfg.title)}</h3><div class="chart-empty">No data yet. History appears after a few collection cycles.</div>`;
      return;
    }
    let t0 = Math.min(...pts.map((p) => p[0]));
    let t1 = Math.max(...pts.map((p) => p[0]));
    if (t1 === t0) { t0 -= 60; t1 += 60; }
    const vmax = cfg.max != null ? cfg.max : niceMax(Math.max(...pts.map((p) => p[1])) * 1.1);
    const x = (t) => L + ((t - t0) / (t1 - t0)) * (W - L - R);
    const y = (v) => T + (1 - Math.min(Math.max(v, 0), vmax) / vmax) * (H - T - B);

    let svg = `<svg class="chart" viewBox="0 0 ${W} ${H}" role="img" aria-label="${esc(cfg.title)}">`;
    for (let i = 0; i <= 4; i++) {
      const v = (vmax * i) / 4;
      const yy = y(v).toFixed(1);
      svg += `<line class="grid-line" x1="${L}" x2="${W - R}" y1="${yy}" y2="${yy}"/>`;
      svg += `<text class="axis-label" x="${L - 6}" y="${Number(yy) + 4}" text-anchor="end">${esc(cfg.fmt(v))}</text>`;
    }
    [[t0, 'start'], [(t0 + t1) / 2, 'middle'], [t1, 'end']].forEach(([t, anchor]) => {
      svg += `<text class="axis-label" x="${x(t).toFixed(1)}" y="${H - 6}" text-anchor="${anchor}">${esc(timeLabel(t, cfg.long))}</text>`;
    });
    cfg.series.forEach((s, i) => {
      let d = '';
      let prev = null;
      for (const [t, v] of s.points) {
        d += `${prev === null || t - prev > cfg.gap ? 'M' : 'L'}${x(t).toFixed(1)},${y(v).toFixed(1)}`;
        prev = t;
      }
      if (d) svg += `<path class="line c${s.color ?? i}" d="${d}"/>`;
    });
    svg += `<line class="hover-line hidden" x1="0" x2="0" y1="${T}" y2="${H - B}"/></svg>`;
    const legend = cfg.series
      .map((s, i) => `<span><span class="swatch c${s.color ?? i}"></span>${esc(s.label)}</span>`)
      .join('');
    el.innerHTML = `<h3>${esc(cfg.title)}</h3><div class="chart-wrap">${svg}<div class="chart-tip hidden"></div></div><div class="legend">${legend}</div>`;

    const wrap = $('.chart-wrap', el);
    const svgEl = $('svg', wrap);
    const tip = $('.chart-tip', wrap);
    const hl = $('.hover-line', svgEl);
    const base = cfg.series.find((s) => s.points.length).points;
    const onMove = (clientX) => {
      const r = svgEl.getBoundingClientRect();
      const sx = ((clientX - r.left) / r.width) * W;
      const t = t0 + ((sx - L) / (W - L - R)) * (t1 - t0);
      let best = 0;
      for (let i = 1; i < base.length; i++) if (Math.abs(base[i][0] - t) < Math.abs(base[best][0] - t)) best = i;
      const tt = base[best][0];
      hl.setAttribute('x1', x(tt));
      hl.setAttribute('x2', x(tt));
      hl.classList.remove('hidden');
      tip.innerHTML = `<div class="muted">${esc(new Date(tt * 1000).toLocaleString())}</div>` + cfg.series.map((s, i) => {
        const p = s.points.find((q) => q[0] === tt);
        return `<div><span class="swatch c${s.color ?? i}"></span>${esc(s.label)}: <b>${esc(p ? cfg.fmt(p[1]) : '–')}</b></div>`;
      }).join('');
      tip.classList.remove('hidden');
      const px = (x(tt) / W) * r.width;
      tip.style.left = `${Math.max(0, Math.min(px + 12, r.width - tip.offsetWidth))}px`;
      tip.style.top = '6px';
    };
    const hide = () => { hl.classList.add('hidden'); tip.classList.add('hidden'); };
    svgEl.addEventListener('mousemove', (e) => onMove(e.clientX));
    svgEl.addEventListener('touchmove', (e) => { if (e.touches[0]) onMove(e.touches[0].clientX); }, { passive: true });
    svgEl.addEventListener('mouseleave', hide);
    svgEl.addEventListener('touchend', hide);
  }

  // ------------------------------------------------------------ router
  const pages = { overview: pageOverview, infrastructure: pageInfrastructure, processes: pageProcesses, advisor: pageAdvisor, settings: pageSettings };

  function route() {
    const name = (location.hash.replace(/^#\/?/, '') || 'overview').split('?')[0];
    const page = pages[name] ? name : 'overview';
    clearTimers();
    state.page = page;
    $$('#nav a').forEach((a) => a.classList.toggle('active', a.dataset.page === page));
    $('#nav').classList.remove('open');
    const root = $('#page');
    root.innerHTML = '<div class="muted">Loading…</div>';
    window.scrollTo(0, 0);
    pages[page](root).catch((err) => showError(root, err));
  }
  window.addEventListener('hashchange', () => { if (!$('#app-view').classList.contains('hidden')) route(); });

  // ------------------------------------------------------------ overview
  function ociSummary(o) {
    switch (o.status) {
      case 'verified': return `${pill('Verified', 'ok')} ${esc([o.shape, o.region, o.availability_domain].filter(Boolean).join(' · '))}`;
      case 'inferred': return `${pill('Likely OCI', 'warn')} <span class="muted">metadata service unavailable</span>`;
      case 'disabled': return pill('Detection disabled');
      case 'pending': return pill('Checking…', 'info');
      default: return '<span class="muted">Not detected</span>';
    }
  }

  async function pageOverview(root) {
    root.innerHTML = `
      <div class="stack">
        <div id="ov-warn"></div>
        <div class="grid cols-4" id="ov-cards"></div>
        <div class="grid cols-2">
          <div class="card" id="ov-identity"></div>
          <div class="card" id="ov-health"></div>
        </div>
        <div class="card">
          <div class="section-title"><h2>History</h2>
            <div class="segmented" id="range">${['1h', '6h', '24h', '7d', '30d'].map((r) => `<button data-range="${r}" class="${r === state.range ? 'active' : ''}">${r}</button>`).join('')}</div>
          </div>
          <div class="grid cols-2">
            <div id="ch-cpu"></div><div id="ch-mem"></div><div id="ch-disk"></div><div id="ch-net"></div>
          </div>
        </div>
        <div class="grid cols-2">
          <div class="card" id="ov-services"></div>
          <div class="card" id="ov-top"></div>
        </div>
        <div class="card" id="ov-alerts"></div>
      </div>`;

    $('#range').addEventListener('click', (ev) => {
      const r = ev.target.dataset && ev.target.dataset.range;
      if (!r) return;
      state.range = r;
      $$('#range button').forEach((b) => b.classList.toggle('active', b.dataset.range === r));
      loadHistory().catch(softError);
    });

    const load = async () => {
      const d = await api('/api/overview');
      if (state.page !== 'overview') return;
      refreshHeader(d);
      renderOverview(d);
      stamp();
    };
    const loadHistory = async () => {
      const [h, alerts] = await Promise.all([
        api(`/api/metrics/history?range=${encodeURIComponent(state.range)}`),
        api('/api/alerts?limit=25'),
      ]);
      if (state.page !== 'overview') return;
      renderHistory(h);
      renderAlertHistory(alerts);
    };
    await load();
    await loadHistory();
    every(load, 10000);
    every(loadHistory, 60000);
  }

  function renderOverview(d) {
    const t = d.thresholds;
    const m = d.metrics;
    $('#ov-warn').innerHTML = d.warnings.map((w) => `<div class="notice warn">${esc(w)}</div>`).join('');

    if (!m) {
      $('#ov-cards').innerHTML = '<div class="card muted">Collecting the first metrics…</div>';
    } else {
      const root = m.filesystems.find((f) => f.mount === '/') || m.filesystems[0];
      const cards = [
        { label: 'CPU', value: fmt.pct(m.cpu.usage_pct), sub: `Load ${fmt.num(m.cpu.load1)} / ${fmt.num(m.cpu.load5)} / ${fmt.num(m.cpu.load15)} · ${m.cpu.logical_cores} cores`, pct: m.cpu.usage_pct, cls: level(m.cpu.usage_pct, t.cpu_warn, t.cpu_crit) },
        { label: 'Memory', value: fmt.pct(m.memory.used_pct), sub: `${fmt.bytes(m.memory.used)} of ${fmt.bytes(m.memory.total)} · ${fmt.bytes(m.memory.available)} available${m.memory.swap_total ? ` · swap ${fmt.pct(m.memory.swap_pct)}` : ' · no swap'}`, pct: m.memory.used_pct, cls: level(m.memory.used_pct, t.mem_warn, t.mem_crit) },
        root
          ? { label: `Disk ${root.mount}`, value: fmt.pct(root.used_pct), sub: `${fmt.bytes(root.used)} of ${fmt.bytes(root.total)} · ${fmt.bytes(root.available)} free`, pct: root.used_pct, cls: level(root.used_pct, t.disk_warn, t.disk_crit) }
          : { label: 'Disk', value: '–', sub: 'No filesystems detected', pct: 0, cls: '' },
        { label: 'Network', value: `↓ ${fmt.rate(m.network.rx_bps)}`, sub: `↑ ${fmt.rate(m.network.tx_bps)} (excluding loopback and container bridges)` },
        { label: 'Uptime', value: fmt.dur(m.uptime_secs), sub: `Booted ${fmt.time(d.host.boot_time)}` },
      ];
      $('#ov-cards').innerHTML = cards.map((c) => `
        <div class="card metric">
          <div class="label">${esc(c.label)}</div>
          <div class="value">${esc(c.value)}</div>
          <div class="sub">${esc(c.sub)}</div>
          ${c.pct != null ? bar(c.pct, c.cls) : ''}
        </div>`).join('');
      applyBars($('#ov-cards'));
    }

    const h = d.host;
    $('#ov-identity').innerHTML = `
      <h2>Machine</h2>
      <dl class="kv">
        <dt>Hostname</dt><dd>${esc(h.hostname)}</dd>
        <dt>Operating system</dt><dd>${esc(h.os)}</dd>
        <dt>Kernel</dt><dd>${esc(h.kernel)}</dd>
        <dt>Architecture</dt><dd>${esc(h.arch)}</dd>
        <dt>CPU</dt><dd>${esc(h.cpu_model)} · ${esc(h.logical_cores)} logical cores</dd>
        <dt>Platform</dt><dd>${esc(h.virtualization || 'Unknown')}</dd>
        <dt>Oracle Cloud</dt><dd>${ociSummary(d.oci)}</dd>
      </dl>`;

    const hs = d.health.status;
    $('#ov-health').innerHTML = `
      <div class="section-title"><h2>System health</h2>${pill(hs === 'healthy' ? 'Healthy' : label(hs), STATE_PILL[hs] || '')}</div>
      ${d.alerts.length
        ? `<ul class="clean">${d.alerts.map((a) => `<li class="row between"><span>${pill(a.level, STATE_PILL[a.level])} ${esc(a.message)}</span><span class="muted small">since ${esc(fmt.ago(a.started_at))}</span></li>`).join('')}</ul>`
        : '<p class="muted">No active alerts. Thresholds can be changed in Settings.</p>'}`;

    const sys = d.systemd;
    const svcs = d.services || [];
    $('#ov-services').innerHTML = `
      <div class="section-title"><h2>Services</h2><a href="#/processes">Details →</a></div>
      ${svcs.length ? `<ul class="clean">${svcs.map((s) => `
        <li class="svc"><div><div class="name">${esc(s.name)}</div><div class="muted small">${esc([s.version, s.detail].filter(Boolean).join(' · ') || (s.installed ? '' : 'Not installed'))}</div></div>
        ${pill(label(s.state), STATE_PILL[s.state] || '')}</li>`).join('')}</ul>` : '<p class="muted">Discovering services…</p>'}
      ${sys && sys.available ? `<p class="muted small">systemd: ${sys.running} running, ${sys.failed} failed, ${sys.total} service units loaded${d.containers_running != null ? ` · ${d.containers_running} container(s) running` : ''}</p>` : ''}`;

    $('#ov-top').innerHTML = `
      <div class="section-title"><h2>Busiest processes</h2><a href="#/processes">All →</a></div>
      <div class="table-wrap"><table>
        <thead><tr><th>Process</th><th class="num">PID</th><th class="num">CPU</th><th class="num">Memory</th></tr></thead>
        <tbody>${(d.top_processes || []).map((p) => `<tr><td>${esc(p.name)}</td><td class="num">${p.pid}</td><td class="num">${fmt.pct(p.cpu_pct)}</td><td class="num">${fmt.bytes(p.mem_bytes)}</td></tr>`).join('') || '<tr><td colspan="4" class="muted">No data yet</td></tr>'}</tbody>
      </table></div>`;
  }

  function renderHistory(h) {
    const P = h.points;
    const long = ['7d', '30d'].includes(h.range);
    const gap = h.bucket_secs * 2.5;
    const series = (key) => P.map((p) => [p.t, p[key]]);
    renderChart($('#ch-cpu'), { title: 'CPU usage', max: 100, fmt: fmt.pct, gap, long, series: [
      { label: 'Average', points: series('cpu'), color: 0 },
      { label: 'Peak', points: series('cpu_max'), color: 1 },
    ] });
    renderChart($('#ch-mem'), { title: 'Memory and swap', max: 100, fmt: fmt.pct, gap, long, series: [
      { label: 'RAM used', points: series('mem_pct'), color: 0 },
      { label: 'Swap used', points: series('swap_pct'), color: 1 },
    ] });
    renderChart($('#ch-disk'), { title: 'Storage', max: 100, fmt: fmt.pct, gap, long, series: [
      { label: 'Root filesystem', points: series('disk_pct'), color: 0 },
      { label: 'Fullest filesystem', points: series('disk_max_pct'), color: 1 },
    ] });
    renderChart($('#ch-net'), { title: 'Network throughput', fmt: fmt.rate, gap, long, series: [
      { label: 'Received', points: series('rx_bps'), color: 2 },
      { label: 'Sent', points: series('tx_bps'), color: 3 },
    ] });
  }

  function renderAlertHistory(alerts) {
    $('#ov-alerts').innerHTML = `
      <h2>Alert history</h2>
      ${alerts.length ? `<div class="table-wrap"><table>
        <thead><tr><th>Level</th><th>Alert</th><th>Started</th><th>Resolved</th></tr></thead>
        <tbody>${alerts.map((a) => `<tr><td>${pill(a.level, STATE_PILL[a.level])}</td><td>${esc(a.message)}</td><td>${esc(fmt.time(a.started_at))}</td><td>${a.resolved_at ? esc(fmt.time(a.resolved_at)) : pill('Active', 'warn')}</td></tr>`).join('')}</tbody>
      </table></div>` : '<p class="muted">No alerts recorded in the retention window.</p>'}`;
  }

  // ------------------------------------------------------------ infrastructure
  async function pageInfrastructure(root) {
    const load = async () => {
      const [h, oci] = await Promise.all([api('/api/host'), api('/api/oci')]);
      if (state.page !== 'infrastructure') return;
      renderInfrastructure(root, h, oci);
      stamp();
    };
    await load();
    every(load, 30000);
  }

  function renderInfrastructure(root, d, oci) {
    const h = d.host;
    const mem = d.memory;
    const cpu = d.cpu;
    const counters = Object.fromEntries(((d.network && d.network.interfaces) || []).map((i) => [i.name, i]));
    const names = Array.from(new Set([...(d.interfaces || []).map((i) => i.name), ...Object.keys(counters)])).sort();
    const addrs = Object.fromEntries((d.interfaces || []).map((i) => [i.name, i]));

    root.innerHTML = `
      <div class="stack">
        <div class="grid cols-2">
          <div class="card"><h2>System</h2><dl class="kv">
            <dt>Hostname</dt><dd>${esc(h.hostname)}</dd>
            <dt>Operating system</dt><dd>${esc(h.os_pretty)}</dd>
            <dt>Distribution</dt><dd>${esc(h.os_name)} ${esc(h.os_version)}</dd>
            <dt>Kernel</dt><dd>${esc(h.kernel)}</dd>
            <dt>Architecture</dt><dd>${esc(h.arch)}</dd>
            <dt>Platform (DMI)</dt><dd>${esc(h.virtualization || 'Unknown')}</dd>
            <dt>Boot time</dt><dd>${esc(fmt.time(h.boot_time))}</dd>
            <dt>Uptime</dt><dd>${esc(fmt.dur(d.uptime_secs))}</dd>
          </dl></div>
          <div class="card"><h2>CPU</h2><dl class="kv">
            <dt>Model</dt><dd>${esc(h.cpu.model)}</dd>
            <dt>Manufacturer</dt><dd>${esc(h.cpu.vendor)}</dd>
            <dt>Architecture</dt><dd>${esc(h.cpu.arch)}</dd>
            <dt>Logical cores</dt><dd>${esc(h.cpu.logical_cores)}</dd>
            <dt>Frequency</dt><dd>${h.cpu.frequency_mhz ? `${esc(h.cpu.frequency_mhz)} MHz` : 'Not reported'}</dd>
            <dt>Usage</dt><dd>${cpu ? fmt.pct(cpu.usage_pct) : '–'}</dd>
            <dt>Load average</dt><dd>${cpu ? `${fmt.num(cpu.load1)} / ${fmt.num(cpu.load5)} / ${fmt.num(cpu.load15)}` : '–'}</dd>
          </dl>
          ${cpu ? `<h3 class="small muted">Per core</h3><div class="core-grid">${cpu.per_core_pct.map((v, i) => `<div>Core ${i}: ${fmt.pct(v)}${bar(v, level(v, 80, 95), true)}</div>`).join('')}</div>` : ''}
          </div>
        </div>

        <div class="grid cols-2">
          <div class="card"><h2>Memory</h2>${mem ? `<dl class="kv">
            <dt>Total RAM</dt><dd>${fmt.bytes(mem.total)}</dd>
            <dt>Used</dt><dd>${fmt.bytes(mem.used)} (${fmt.pct(mem.used_pct)})</dd>
            <dt>Available</dt><dd>${fmt.bytes(mem.available)}</dd>
            <dt>Swap</dt><dd>${mem.swap_total ? `${fmt.bytes(mem.swap_used)} of ${fmt.bytes(mem.swap_total)} (${fmt.pct(mem.swap_pct)})` : 'Not configured'}</dd>
          </dl>${bar(mem.used_pct, level(mem.used_pct, 80, 92))}` : '<p class="muted">Collecting…</p>'}</div>
          <div class="card"><h2>Block devices</h2>
            ${h.block_devices.length ? `<table><thead><tr><th>Device</th><th class="num">Size</th><th>Type</th><th>Model</th></tr></thead><tbody>
              ${h.block_devices.map((b) => `<tr><td>${esc(b.name)}</td><td class="num">${fmt.bytes(b.size_bytes)}</td><td>${b.rotational == null ? '–' : b.rotational ? 'HDD' : 'SSD / virtual'}</td><td>${esc(b.model || '–')}</td></tr>`).join('')}
            </tbody></table>` : '<p class="muted">No block devices visible.</p>'}
          </div>
        </div>

        <div class="card"><h2>Filesystems</h2><div class="table-wrap"><table>
          <thead><tr><th>Mount</th><th>Device</th><th>Type</th><th class="num">Size</th><th class="num">Used</th><th class="num">Free</th><th>Usage</th></tr></thead>
          <tbody>${(d.filesystems || []).map((f) => `<tr>
            <td>${esc(f.mount)}</td><td>${esc(f.device)}</td><td>${esc(f.fs_type)}</td>
            <td class="num">${fmt.bytes(f.total)}</td><td class="num">${fmt.bytes(f.used)}</td><td class="num">${fmt.bytes(f.available)}</td>
            <td>${fmt.pct(f.used_pct)}${bar(f.used_pct, level(f.used_pct, 80, 90), true)}</td></tr>`).join('') || '<tr><td colspan="7" class="muted">No filesystems detected</td></tr>'}</tbody>
        </table></div></div>

        <div class="card"><h2>Network interfaces</h2><div class="table-wrap"><table>
          <thead><tr><th>Interface</th><th>State</th><th>Addresses</th><th class="num">Receiving</th><th class="num">Sending</th><th class="num">Total in</th><th class="num">Total out</th></tr></thead>
          <tbody>${names.map((n) => {
            const a = addrs[n] || { addresses: [] };
            const c = counters[n] || {};
            return `<tr><td>${esc(n)}${a.mac ? `<div class="muted small">${esc(a.mac)}</div>` : ''}</td>
              <td>${esc(a.state || '–')}</td>
              <td>${a.addresses.map((x) => `<div>${esc(x.address)}/${esc(x.prefix)} <span class="muted small">${esc(label(x.kind))}</span></div>`).join('') || '<span class="muted">–</span>'}</td>
              <td class="num">${fmt.rate(c.rx_bps)}</td><td class="num">${fmt.rate(c.tx_bps)}</td>
              <td class="num">${fmt.bytes(c.rx_bytes)}</td><td class="num">${fmt.bytes(c.tx_bytes)}</td></tr>`;
          }).join('') || '<tr><td colspan="7" class="muted">No interfaces detected</td></tr>'}</tbody>
        </table></div>
        <p class="muted small">"tailscale" marks addresses in Tailscale's ranges. Public IPs on Oracle Cloud are usually NAT-mapped and do not appear on the VM's interfaces.</p></div>

        ${renderOci(oci)}
      </div>`;
    applyBars(root);
  }

  function renderOci(o) {
    const statusText = {
      verified: ['Verified', 'ok', 'The OCI instance metadata service answered. The values below come directly from Oracle.'],
      inferred: ['Likely OCI', 'warn', 'DMI data says this is Oracle Cloud, but the metadata service could not be read.'],
      not_detected: ['Not detected', '', 'This machine does not look like an Oracle Cloud instance.'],
      disabled: ['Disabled', '', 'OCI detection is turned off (INFRAPULSE_OCI_METADATA=off).'],
      pending: ['Checking', 'info', 'Detection has not finished yet.'],
    }[o.status] || ['Unknown', '', ''];
    const i = o.instance;
    return `
      <div class="card">
        <div class="section-title"><h2>Oracle Cloud</h2>${pill(statusText[0], statusText[1])}</div>
        <p class="muted">${esc(statusText[2])}${o.error ? ` (${esc(o.error)})` : ''}</p>
        ${o.evidence && o.evidence.length ? `<ul class="bullets small">${o.evidence.map((e) => `<li>${esc(e)}</li>`).join('')}</ul>` : ''}
        ${i ? `<dl class="kv">
          <dt>Display name</dt><dd>${esc(i.display_name || '–')}</dd>
          <dt>Shape</dt><dd>${esc(i.shape || '–')}${i.always_free_eligible_shape ? ` ${pill('Always Free eligible shape', 'info plain')}` : ''}</dd>
          <dt>Allocated OCPUs / memory</dt><dd>${esc(i.ocpus ?? '–')} OCPU · ${esc(i.memory_gb ?? '–')} GB</dd>
          <dt>Network bandwidth</dt><dd>${i.networking_bandwidth_gbps != null ? `${esc(i.networking_bandwidth_gbps)} Gbps` : '–'}</dd>
          <dt>Region</dt><dd>${esc(i.canonical_region || i.region || '–')}</dd>
          <dt>Availability domain</dt><dd>${esc(i.availability_domain || '–')}</dd>
          <dt>Fault domain</dt><dd>${esc(i.fault_domain || '–')}</dd>
          <dt>State</dt><dd>${esc(i.state || '–')}</dd>
          <dt>Created</dt><dd>${i.time_created ? esc(new Date(i.time_created).toLocaleString()) : '–'}</dd>
          <dt>Instance OCID</dt><dd>${esc(i.instance_id || '–')} <span class="muted small">(shortened)</span></dd>
          <dt>Image OCID</dt><dd>${esc(i.image_id || '–')} <span class="muted small">(shortened)</span></dd>
        </dl>` : ''}
        ${o.vnics && o.vnics.length ? `<h3>VNICs</h3><table><thead><tr><th>Private IP</th><th>Subnet</th><th>Gateway</th><th>MAC</th></tr></thead><tbody>
          ${o.vnics.map((v) => `<tr><td>${esc(v.private_ip || '–')}</td><td>${esc(v.subnet_cidr || '–')}</td><td>${esc(v.virtual_router_ip || '–')}</td><td>${esc(v.mac || '–')}</td></tr>`).join('')}
        </tbody></table>` : ''}
        <h3>What InfraPulse can and cannot know</h3>
        <div class="table-wrap"><table>
          <thead><tr><th>Kind</th><th>Source</th><th>Shown here?</th></tr></thead>
          <tbody>
            <tr><td>Instance allocation (shape, OCPUs, memory, region)</td><td>OCI instance metadata service</td><td>Yes, when verified</td></tr>
            <tr><td>Guest OS resources (CPUs, RAM, disks, usage)</td><td>Linux kernel, /proc, sysinfo</td><td>Yes</td></tr>
            <tr><td>Tenancy quotas, remaining Always Free allowance, other instances, billing</td><td>OCI APIs / Console only</td><td>No. Check Governance → Limits, Quotas and Usage in the OCI Console.</td></tr>
          </tbody>
        </table></div>
      </div>`;
  }

  // ------------------------------------------------------------ processes & services
  const PROC_COLS = [
    ['pid', 'PID', true], ['name', 'Name', false], ['user', 'User', false], ['state', 'State', false],
    ['cpu_pct', 'CPU', true], ['mem_bytes', 'Memory', true], ['threads', 'Threads', true], ['started_at', 'Started', true],
  ];

  async function pageProcesses(root) {
    root.innerHTML = `
      <div class="stack">
        <div class="card">
          <div class="section-title"><h2>Processes</h2><span class="muted" id="proc-count"></span></div>
          <div class="row"><input id="proc-filter" type="search" placeholder="Filter by name, user or PID" value="${esc(state.proc.filter)}" aria-label="Filter processes"></div>
          <div class="table-wrap"><table id="proc-table">
            <thead><tr>${PROC_COLS.map(([k, l, n]) => `<th class="sortable${n ? ' num' : ''}" data-key="${k}">${l}</th>`).join('')}</tr></thead>
            <tbody></tbody>
          </table></div>
          <p class="muted small">Read-only. CPU is a percentage of one core (like <code>top</code>). Command lines are not shown because they often contain secrets. Kernel threads are hidden.</p>
        </div>
        <div class="card"><h2>Key services</h2><div id="svc-known" class="grid cols-3"><p class="muted">Discovering…</p></div></div>
        <div class="card">
          <div class="section-title"><h2>systemd services</h2><span class="muted" id="svc-count"></span></div>
          <div class="row">
            <input id="svc-filter" type="search" placeholder="Filter units" value="${esc(state.svc.filter)}" aria-label="Filter units">
            <select id="svc-state" aria-label="Unit state">
              ${['all', 'running', 'failed', 'inactive', 'exited'].map((s) => `<option value="${s}"${s === state.svc.state ? ' selected' : ''}>${s}</option>`).join('')}
            </select>
          </div>
          <div class="table-wrap"><table id="svc-table">
            <thead><tr><th>Unit</th><th>State</th><th>Description</th></tr></thead><tbody></tbody>
          </table></div>
        </div>
        <div class="grid cols-2">
          <div class="card"><h2>Docker containers</h2><div id="containers"></div></div>
          <div class="card"><h2>Ollama models</h2><div id="ollama"></div></div>
        </div>
        <div class="card"><h2>Listening TCP ports</h2><div id="ports"></div></div>
      </div>`;

    $('#proc-filter').addEventListener('input', (e) => { state.proc.filter = e.target.value; renderProcTable(); });
    $('#proc-table thead').addEventListener('click', (e) => {
      const k = e.target.dataset && e.target.dataset.key;
      if (!k) return;
      state.proc.desc = state.proc.key === k ? !state.proc.desc : !['name', 'user', 'state'].includes(k);
      state.proc.key = k;
      renderProcTable();
    });
    $('#svc-filter').addEventListener('input', (e) => { state.svc.filter = e.target.value; renderUnits(); });
    $('#svc-state').addEventListener('change', (e) => { state.svc.state = e.target.value; renderUnits(); });

    const loadProcs = async () => {
      const d = await api('/api/processes?limit=2000');
      if (state.page !== 'processes') return;
      state.proc.data = d.processes;
      renderProcTable();
      stamp();
    };
    const loadServices = async () => {
      let d;
      try { d = await api('/api/services'); } catch (e) {
        if (e instanceof AuthError) throw e;
        $('#svc-known').innerHTML = `<p class="muted">${esc(e.message)}</p>`;
        return;
      }
      if (state.page !== 'processes') return;
      state.svc.data = d;
      renderServices(d);
    };
    await Promise.all([loadProcs(), loadServices()]);
    every(loadProcs, 10000);
    every(loadServices, 30000);
  }

  function renderProcTable() {
    const { key, desc, filter, data } = state.proc;
    const f = filter.trim().toLowerCase();
    let rows = f ? data.filter((p) => p.name.toLowerCase().includes(f) || p.user.toLowerCase().includes(f) || String(p.pid) === f) : data.slice();
    rows.sort((a, b) => {
      const x = a[key], y = b[key];
      const c = typeof x === 'string' ? x.localeCompare(y) : x - y;
      return desc ? -c : c;
    });
    const total = rows.length;
    rows = rows.slice(0, 300);
    $('#proc-count').textContent = `${total} shown of ${data.length}${total > 300 ? ' (first 300)' : ''}`;
    $$('#proc-table th').forEach((th) => {
      th.classList.toggle('sorted-asc', th.dataset.key === key && !desc);
      th.classList.toggle('sorted-desc', th.dataset.key === key && desc);
    });
    $('#proc-table tbody').innerHTML = rows.map((p) => `<tr>
      <td class="num">${p.pid}</td><td>${esc(p.name)}</td><td>${esc(p.user)}</td><td>${esc(p.state)}</td>
      <td class="num">${fmt.pct(p.cpu_pct)}</td><td class="num">${fmt.bytes(p.mem_bytes)} <span class="muted small">${fmt.pct(p.mem_pct)}</span></td>
      <td class="num">${p.threads}</td><td class="num" title="${esc(fmt.time(p.started_at))}">${esc(fmt.ago(p.started_at))}</td></tr>`).join('') ||
      '<tr><td colspan="8" class="muted">No matching processes</td></tr>';
  }

  function renderUnits() {
    const d = state.svc.data;
    if (!d) return;
    const sys = d.systemd;
    if (!sys.available) {
      $('#svc-table tbody').innerHTML = `<tr><td colspan="3" class="muted">${esc(sys.error || 'systemd is not available')}</td></tr>`;
      return;
    }
    const f = state.svc.filter.trim().toLowerCase();
    const st = state.svc.state;
    const rows = sys.units.filter((u) => {
      if (f && !(u.unit.toLowerCase().includes(f) || u.description.toLowerCase().includes(f))) return false;
      if (st === 'running') return u.sub === 'running';
      if (st === 'failed') return u.active === 'failed';
      if (st === 'inactive') return u.active === 'inactive';
      if (st === 'exited') return u.sub === 'exited';
      return true;
    });
    $('#svc-count').textContent = `${sys.running} running · ${sys.failed} failed · ${sys.total} total`;
    $('#svc-table tbody').innerHTML = rows.map((u) => {
      const cls = u.active === 'failed' ? 'crit' : u.sub === 'running' ? 'ok' : '';
      return `<tr><td>${esc(u.unit)}</td><td>${pill(`${u.active} / ${u.sub}`, cls)}</td><td>${esc(u.description)}</td></tr>`;
    }).join('') || '<tr><td colspan="3" class="muted">No matching units</td></tr>';
  }

  function renderServices(d) {
    $('#svc-known').innerHTML = d.known.map((s) => `
      <div class="card flat">
        <div class="svc"><span class="name">${esc(s.name)}</span>${pill(label(s.state), STATE_PILL[s.state] || '')}</div>
        <div class="muted small">${esc(s.version || (s.installed ? 'Version unknown' : 'Not installed'))}</div>
        ${s.unit ? `<div class="small">Unit: <code>${esc(s.unit)}</code></div>` : ''}
        ${s.ports.length ? `<div class="small">Ports: ${s.ports.map((p) => esc(p)).join(', ')}</div>` : ''}
        ${s.detail ? `<div class="small muted">${esc(s.detail)}</div>` : ''}
      </div>`).join('');
    renderUnits();

    const dk = d.docker;
    $('#containers').innerHTML = !dk.installed
      ? '<p class="muted">Docker is not installed.</p>'
      : !dk.accessible
        ? `<p class="muted">${esc(dk.note || 'Docker is installed but not accessible.')}</p>`
        : dk.containers.length
          ? `<div class="table-wrap"><table><thead><tr><th>Name</th><th>Image</th><th>State</th><th>Status</th></tr></thead><tbody>
              ${dk.containers.map((c) => `<tr><td>${esc(c.name)}<div class="muted small">${esc(c.id)}</div></td><td>${esc(c.image)}</td><td>${pill(c.state, c.state === 'running' ? 'ok' : c.state === 'exited' ? '' : 'warn')}</td><td>${esc(c.status)}</td></tr>`).join('')}
            </tbody></table></div><p class="muted small">Docker ${esc(dk.version || '')}</p>`
          : `<p class="muted">Docker ${esc(dk.version || '')} is running with no containers.</p>`;

    const ol = d.ollama;
    $('#ollama').innerHTML = !ol.installed && !ol.reachable
      ? '<p class="muted">Ollama is not installed.</p>'
      : !ol.reachable
        ? `<p class="muted">${esc(ol.note || 'Ollama API not reachable.')}</p>`
        : ol.models.length
          ? `<table><thead><tr><th>Model</th><th>Parameters</th><th>Quantization</th><th class="num">Size</th></tr></thead><tbody>
              ${ol.models.map((m) => `<tr><td>${esc(m.name)}${ol.loaded.includes(m.name) ? ` ${pill('loaded', 'ok')}` : ''}</td><td>${esc(m.parameter_size || '–')}</td><td>${esc(m.quantization || '–')}</td><td class="num">${fmt.bytes(m.size_bytes)}</td></tr>`).join('')}
            </tbody></table><p class="muted small">Ollama ${esc(ol.version || '')}</p>`
          : `<p class="muted">Ollama ${esc(ol.version || '')} is running with no models installed.</p>`;

    const exposure = { loopback: ['localhost only', 'ok'], all_interfaces: ['all interfaces', 'warn'], specific: ['specific address', 'info'] };
    $('#ports').innerHTML = d.listening.length ? `<div class="table-wrap"><table>
      <thead><tr><th class="num">Port</th><th>Address</th><th>Reachable from</th><th>Process</th></tr></thead>
      <tbody>${d.listening.map((p) => {
        const [t, c] = exposure[p.exposure] || [p.exposure, ''];
        return `<tr><td class="num">${p.port}</td><td>${esc(p.address)} <span class="muted small">${esc(p.proto)}</span></td><td>${pill(t, c)}</td><td>${p.process ? `${esc(p.process)} <span class="muted small">PID ${p.pid}</span>` : '<span class="muted">not visible to InfraPulse</span>'}</td></tr>`;
      }).join('')}</tbody></table></div>
      <p class="muted small">"All interfaces" means the port accepts connections on every network the VM is attached to. Whether the internet can reach it also depends on the OCI Security List / NSG and the host firewall.</p>`
      : '<p class="muted">No listening TCP ports found.</p>';
  }

  // ------------------------------------------------------------ advisor
  async function pageAdvisor(root) {
    const load = async () => {
      const d = await api('/api/advisor');
      if (state.page !== 'advisor') return;
      renderAdvisor(root, d);
      stamp();
    };
    await load();
    every(load, 60000);
  }

  function renderAdvisor(root, d) {
    const c = d.capacity;
    const rowR = (name, key, f) => `<tr><td>${name}</td><td class="num">${f(c.total[key])}</td><td class="num">${f(c.available[key])}</td><td class="num">${key === 'cpu_cores' ? '–' : f(c.reserve[key])}</td><td class="num"><b>${f(c.headroom[key])}</b></td></tr>`;
    const verdictText = { suitable: 'Suitable', limited: 'Limited', not_recommended: 'Not recommended' };
    const range = (a, b, f) => `${f(a)} – ${f(b)}`;
    root.innerHTML = `
      <div class="stack">
        <div class="notice">${esc(d.disclaimer)}</div>
        <div class="card">
          <h2>Capacity</h2>
          <div class="table-wrap"><table>
            <thead><tr><th>Resource</th><th class="num">Total (guest OS)</th><th class="num">Available now</th><th class="num">Kept in reserve</th><th class="num">Headroom for new workloads</th></tr></thead>
            <tbody>
              ${rowR('CPU', 'cpu_cores', fmt.cores)}
              ${rowR('Memory', 'mem_bytes', fmt.bytes)}
              ${rowR('Disk (root filesystem)', 'disk_bytes', fmt.bytes)}
            </tbody>
          </table></div>
          <p class="muted small">CPU availability is the idle share averaged over the last hour (average ${fmt.pct(c.cpu_avg_pct)}, peak ${fmt.pct(c.cpu_peak_pct)}, ${c.history_samples} samples). Memory headroom uses the lowest available memory seen in that hour.</p>
          <ul class="bullets small">${c.notes.map((n) => `<li>${esc(n)}</li>`).join('')}</ul>
        </div>
        <div class="grid cols-2">
          ${d.recommendations.map((r) => `
            <div class="card rec">
              <h3>${esc(r.name)} ${pill(verdictText[r.verdict] || r.verdict, STATE_PILL[r.verdict] || '')}</h3>
              ${r.already_installed ? `<div>${pill('Already installed', 'info plain')}</div>` : ''}
              <div class="reqs">
                <div><b>CPU</b>${esc(range(r.requirements.cpu_cores_min, r.requirements.cpu_cores_rec, (v) => v))} cores</div>
                <div><b>Memory</b>${esc(range(r.requirements.mem_min_bytes, r.requirements.mem_rec_bytes, fmt.bytes))}</div>
                <div><b>Disk</b>${esc(range(r.requirements.disk_min_bytes, r.requirements.disk_rec_bytes, fmt.bytes))}</div>
              </div>
              <div class="small muted">Estimated minimum – recommended. Headroom now: ${fmt.cores(c.headroom.cpu_cores)}, ${fmt.bytes(c.headroom.mem_bytes)} RAM, ${fmt.bytes(c.headroom.disk_bytes)} disk.</div>
              <p class="small">After adding the recommended size: CPU ~${fmt.pct(r.pressure.cpu_pct_after)}, RAM ~${fmt.pct(r.pressure.mem_pct_after)}, disk ~${fmt.pct(r.pressure.disk_pct_after)}
                ${pill(`${r.pressure.level} pressure`, { low: 'ok', moderate: 'warn', high: 'crit' }[r.pressure.level] || '')}</p>
              <details open><summary>Reasoning</summary><ul class="bullets small">${r.reasoning.map((x) => `<li>${esc(x)}</li>`).join('')}</ul></details>
              <details><summary>Limitations</summary><ul class="bullets small">${r.limitations.map((x) => `<li>${esc(x)}</li>`).join('')}</ul></details>
              ${r.model_tiers.length ? `<details open><summary>Model sizes</summary><table>
                <thead><tr><th>Model size</th><th class="num">RAM</th><th class="num">Disk</th><th>Fits now?</th></tr></thead>
                <tbody>${r.model_tiers.map((t) => `<tr><td>${esc(t.label)}</td><td class="num">${fmt.bytes(t.mem_bytes)}</td><td class="num">${fmt.bytes(t.disk_bytes)}</td><td>${t.fits ? pill('Yes', 'ok') : pill('No', 'crit')}</td></tr>`).join('')}</tbody>
              </table></details>` : ''}
            </div>`).join('')}
        </div>
      </div>`;
  }

  // ------------------------------------------------------------ settings
  const THRESHOLDS = [['cpu', 'CPU'], ['mem', 'Memory'], ['disk', 'Disk'], ['swap', 'Swap']];

  async function pageSettings(root) {
    const [d, tokens] = await Promise.all([api('/api/settings'), api('/api/tokens').catch(() => [])]);
    if (state.page !== 'settings') return;
    const s = d.settings;
    const rt = d.runtime;
    root.innerHTML = `
      <div class="stack">
        <form class="card" id="settings-form">
          <h2>Monitoring</h2>
          <div class="grid cols-3">
            <label>Collection interval (seconds, 5–3600)<input name="collect_interval_secs" type="number" min="5" max="3600" required value="${esc(s.collect_interval_secs)}"></label>
            <label>History retention (days, 1–365)<input name="retention_days" type="number" min="1" max="365" required value="${esc(s.retention_days)}"></label>
            <label class="check"><input name="alert_failed_units" type="checkbox"${s.alert_failed_units ? ' checked' : ''}> Alert on failed systemd services</label>
          </div>
          <h3>Alert thresholds (% used)</h3>
          <div class="grid cols-4">
            ${THRESHOLDS.map(([k, l]) => `<div>
              <label>${l} warning<input name="${k}_warn" type="number" min="1" max="100" step="0.5" required value="${esc(s[`${k}_warn`])}"></label>
              <label>${l} critical<input name="${k}_crit" type="number" min="1" max="100" step="0.5" required value="${esc(s[`${k}_crit`])}"></label>
            </div>`).join('')}
          </div>
          <div class="row"><button class="primary" type="submit">Save settings</button><span id="settings-msg" class="muted"></span></div>
          <p class="muted small">At a 15-second interval, 7 days of history is roughly 40,000 rows (a few MB). Older data is deleted hourly.</p>
        </form>

        <div class="grid cols-2">
          <form class="card" id="password-form">
            <h2>Change password</h2>
            <label>Current password<input name="current_password" type="password" autocomplete="current-password" required></label>
            <label>New password (at least 10 characters)<input name="new_password" type="password" autocomplete="new-password" minlength="10" required></label>
            <label>Repeat new password<input name="repeat" type="password" autocomplete="new-password" minlength="10" required></label>
            <div class="row"><button class="primary" type="submit">Change password</button><span id="password-msg" class="muted"></span></div>
            <p class="muted small">Other signed-in browsers are signed out after a change.</p>
          </form>

          <div class="card">
            <h2>Runtime</h2>
            <dl class="kv">
              <dt>Version</dt><dd>${esc(rt.version)}</dd>
              <dt>Listening on</dt><dd>${esc(rt.bind)} ${rt.loopback_only ? pill('localhost only', 'ok') : pill('network reachable', 'warn')}</dd>
              <dt>Data directory</dt><dd><code>${esc(rt.data_dir)}</code></dd>
              <dt>Config file</dt><dd>${rt.config_file ? `<code>${esc(rt.config_file)}</code>` : 'none (defaults)'}</dd>
              <dt>Session lifetime</dt><dd>${esc(rt.session_ttl_hours)} hours</dd>
              <dt>Trust proxy headers</dt><dd>${rt.trust_proxy ? 'yes' : 'no'}</dd>
            </dl>
            <p class="muted small">The listen address, cookies and proxy settings are changed in the config file, followed by <code>sudo systemctl restart infrapulse</code>.</p>
          </div>
        </div>

        <div class="card">
          <h2>API tokens</h2>
          <p class="muted small">Tokens give read-only access to the API (GET requests) for scripts and integrations: <code>curl -H "Authorization: Bearer &lt;token&gt;" http://127.0.0.1:8080/api/metrics/current</code></p>
          <form id="token-form" class="row">
            <input name="name" placeholder="Token name, e.g. home-assistant" maxlength="64" required aria-label="Token name">
            <button class="primary" type="submit">Create token</button>
          </form>
          <div id="token-new"></div>
          <div class="table-wrap"><table id="token-table">
            <thead><tr><th>Name</th><th>Prefix</th><th>Created</th><th>Last used</th><th></th></tr></thead>
            <tbody></tbody>
          </table></div>
        </div>
      </div>`;

    renderTokens(tokens);

    $('#settings-form').addEventListener('submit', async (ev) => {
      ev.preventDefault();
      const f = ev.target;
      const body = { alert_failed_units: f.alert_failed_units.checked };
      ['collect_interval_secs', 'retention_days'].forEach((k) => { body[k] = parseInt(f[k].value, 10); });
      THRESHOLDS.forEach(([k]) => { body[`${k}_warn`] = Number(f[`${k}_warn`].value); body[`${k}_crit`] = Number(f[`${k}_crit`].value); });
      const msg = $('#settings-msg');
      try {
        await api('/api/settings', { method: 'PUT', body });
        msg.className = 'muted';
        msg.textContent = 'Saved.';
      } catch (e) {
        msg.className = 'error';
        msg.textContent = e.message;
      }
    });

    $('#password-form').addEventListener('submit', async (ev) => {
      ev.preventDefault();
      const f = ev.target;
      const msg = $('#password-msg');
      if (f.new_password.value !== f.repeat.value) {
        msg.className = 'error';
        msg.textContent = 'The new passwords do not match.';
        return;
      }
      try {
        await api('/api/auth/password', { method: 'POST', body: { current_password: f.current_password.value, new_password: f.new_password.value } });
        f.reset();
        msg.className = 'muted';
        msg.textContent = 'Password changed.';
      } catch (e) {
        msg.className = 'error';
        msg.textContent = e.message;
      }
    });

    $('#token-form').addEventListener('submit', async (ev) => {
      ev.preventDefault();
      const f = ev.target;
      try {
        const t = await api('/api/tokens', { method: 'POST', body: { name: f.name.value } });
        f.reset();
        $('#token-new').innerHTML = `<div class="notice warn">Copy this token now. It will not be shown again.</div><div class="token-box">${esc(t.token)}</div>`;
        renderTokens(await api('/api/tokens'));
      } catch (e) {
        $('#token-new').innerHTML = `<p class="error">${esc(e.message)}</p>`;
      }
    });

    $('#token-table').addEventListener('click', async (ev) => {
      const id = ev.target.dataset && ev.target.dataset.revoke;
      if (!id) return;
      if (!window.confirm('Revoke this token? Integrations using it will stop working.')) return;
      try {
        await api(`/api/tokens/${encodeURIComponent(id)}`, { method: 'DELETE' });
        renderTokens(await api('/api/tokens'));
      } catch (e) {
        $('#token-new').innerHTML = `<p class="error">${esc(e.message)}</p>`;
      }
    });
    stamp();
  }

  function renderTokens(tokens) {
    $('#token-table tbody').innerHTML = tokens.map((t) => `<tr>
      <td>${esc(t.name)}</td><td><code>${esc(t.prefix)}…</code></td><td>${esc(fmt.time(t.created_at))}</td>
      <td>${t.last_used_at ? esc(fmt.ago(t.last_used_at)) : '<span class="muted">never</span>'}</td>
      <td><button class="danger" data-revoke="${esc(t.id)}">Revoke</button></td></tr>`).join('') ||
      '<tr><td colspan="5" class="muted">No tokens yet.</td></tr>';
  }

  // ------------------------------------------------------------ boot
  async function boot() {
    fetch('/api/health').then((r) => r.json()).then((h) => { $('#version').textContent = `InfraPulse ${h.version}`; }).catch(() => {});
    try {
      await api('/api/auth/me');
      showApp();
    } catch (e) {
      if (!(e instanceof AuthError)) showLogin(e.message);
    }
  }
  boot();
})();
