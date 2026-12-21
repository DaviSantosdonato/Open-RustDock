/* Open RustDock — painel local. Sem dependências: fala só com a API do
   próprio binário em /api/*. Todo texto vindo do servidor entra por
   textContent/createTextNode, nunca por innerHTML. */
(function () {
  'use strict';

  var $ = function (id) { return document.getElementById(id); };
  var state = {
    data: null,
    view: 'overview',
    busy: false,
    loading: false,
    logsKey: null,
    logsName: '',
    logTimer: null,
    toastTimer: null,
    lastUpdate: null
  };

  var VIEWS = {
    overview: ['Visão geral', 'O que está no armazenamento local e como está o motor.'],
    containers: ['Contêineres', 'Inicie, pare, reinicie, veja logs ou remova contêineres deste computador.'],
    images: ['Imagens', 'Imagens baixadas ou construídas localmente, com tamanho e camadas.'],
    volumes: ['Volumes', 'Dados que continuam existindo depois que o contêiner para.'],
    networks: ['Redes', 'As redes embutidas (bridge, host, none) e as criadas com rustdock network create.']
  };

  // --- DOM seguro ---------------------------------------------------------

  function h(tag, attrs) {
    var el = document.createElement(tag);
    if (attrs) {
      Object.keys(attrs).forEach(function (k) {
        var v = attrs[k];
        if (v === null || v === undefined || v === false) return;
        if (k === 'class') el.className = v;
        else if (k === 'text') el.textContent = v;
        else if (k.indexOf('on') === 0 && typeof v === 'function') el.addEventListener(k.slice(2).toLowerCase(), v);
        else el.setAttribute(k, v === true ? '' : String(v));
      });
    }
    for (var i = 2; i < arguments.length; i++) append(el, arguments[i]);
    return el;
  }

  function append(el, kid) {
    if (kid === null || kid === undefined || kid === false) return;
    if (Array.isArray(kid)) { kid.forEach(function (k) { append(el, k); }); return; }
    el.appendChild(kid.nodeType ? kid : document.createTextNode(String(kid)));
  }

  // Ícones constantes (nunca interpolam dados do servidor).
  var ICON_PATHS = {
    box: '<path d="M12 3 4 7v10l8 4 8-4V7l-8-4Zm0 0v18M4 7l8 4 8-4"/>',
    layers: '<path d="M12 4 4 8l8 4 8-4-8-4ZM4 12l8 4 8-4M4 16l8 4 8-4"/>',
    volume: '<rect x="5" y="4" width="14" height="16" rx="2"/><path d="M5 9h14M10 4v5"/>',
    globe: '<circle cx="12" cy="12" r="8.5"/><path d="M3.5 12h17M12 3.5c3.5 3.5 3.5 13.5 0 17M12 3.5c-3.5 3.5-3.5 13.5 0 17"/>',
    disk: '<path d="M4 6c0-1.7 3.6-3 8-3s8 1.3 8 3-3.6 3-8 3-8-1.3-8-3Zm0 0v12c0 1.7 3.6 3 8 3s8-1.3 8-3V6M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3"/>',
    play: '<path d="M8 5.5v13l11-6.5-11-6.5Z"/>',
    stop: '<rect x="6" y="6" width="12" height="12" rx="2.5"/>',
    restart: '<path d="M20 12a8 8 0 1 1-2.35-5.65M20 4v4h-4"/>',
    logs: '<path d="M5 7h14M5 12h14M5 17h9"/>',
    trash: '<path d="M4 7h16M10 11v6M14 11v6M6 7l1 13h10l1-13M9 7V4h6v3"/>',
    spark: '<path d="M12 3v4M12 17v4M3 12h4M17 12h4M6 6l2.5 2.5M15.5 15.5 18 18M6 18l2.5-2.5M15.5 8.5 18 6"/>',
    warn: '<path d="M12 4 3 20h18L12 4Zm0 7v4M12 17.5v.01"/>',
    rocket: '<path d="M12 3c3.5 1.6 5.5 5 5.5 9l-2.5 3h-6l-2.5-3C6.5 8 8.5 4.6 12 3Zm0 6.5v.01M8 15l-2 2.5 3.5-.5M16 15l2 2.5-3.5-.5M10 19.5 12 21l2-1.5"/>'
  };
  function icon(name) {
    var tpl = document.createElement('template');
    tpl.innerHTML = '<svg viewBox="0 0 24 24" aria-hidden="true">' + (ICON_PATHS[name] || '') + '</svg>';
    return tpl.content.firstChild;
  }

  // --- avisos -------------------------------------------------------------

  function toast(msg, isError) {
    var t = $('toast');
    t.textContent = msg;
    t.className = 'toast' + (isError ? ' is-error' : '');
    t.hidden = false;
    if (state.toastTimer) clearTimeout(state.toastTimer);
    state.toastTimer = setTimeout(function () { t.hidden = true; }, isError ? 6500 : 3600);
  }

  // --- tema ---------------------------------------------------------------

  function applyTheme(theme) {
    document.documentElement.setAttribute('data-theme', theme);
    try { localStorage.setItem('rustdock-theme', theme); } catch (e) { /* sem localStorage */ }
  }
  function initTheme() {
    var saved = null;
    try { saved = localStorage.getItem('rustdock-theme'); } catch (e) { /* ignora */ }
    applyTheme(saved === 'dark' ? 'dark' : 'light');
    $('theme').addEventListener('click', function () {
      var now = document.documentElement.getAttribute('data-theme');
      applyTheme(now === 'dark' ? 'light' : 'dark');
    });
  }

  // --- estado -------------------------------------------------------------

  function setConn(kind, text) {
    var el = $('conn');
    el.className = 'live' + (kind === 'live' ? ' is-live' : kind === 'error' ? ' is-error' : '');
    $('conn-text').textContent = text;
  }

  function refresh() {
    if (state.loading) return Promise.resolve();
    state.loading = true;
    return fetch('/api/state', { cache: 'no-store' })
      .then(function (r) {
        if (!r.ok) throw new Error('HTTP ' + r.status);
        return r.json();
      })
      .then(function (data) {
        state.data = data;
        state.lastUpdate = new Date();
        setConn('live', 'ao vivo');
        render();
      })
      .catch(function (e) {
        setConn('error', 'sem conexão com o motor');
        if (!state.data) {
          $('view').replaceChildren(h('div', { class: 'card' },
            h('div', { class: 'empty' },
              h('div', { class: 'empty-icon' }, icon('warn')),
              h('h3', {}, 'Não deu para falar com o motor'),
              h('p', {}, 'Confira se o painel ainda está rodando no terminal e recarregue a página. Detalhe: ' + (e && e.message ? e.message : String(e))))));
        }
      })
      .then(function () { state.loading = false; });
  }

  function act(action, id, name) {
    if (state.busy) return;
    if (action === 'remove' && !window.confirm('Remover o contêiner "' + name + '"? Se estiver rodando, ele será parado à força.')) return;
    if (action === 'prune' && !window.confirm('Remover contêineres parados e blobs órfãos do armazenamento?')) return;
    state.busy = true;
    render();
    fetch('/api/action', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ action: action, id: id || '' })
    })
      .then(function (r) { return r.json().catch(function () { return { ok: false, error: 'HTTP ' + r.status }; }); })
      .then(function (j) {
        if (!j.ok) throw new Error(j.error || 'a ação falhou');
        toast(j.message || 'feito');
      })
      .catch(function (e) { toast(e && e.message ? e.message : String(e), true); })
      .then(function () { state.busy = false; return refresh(); });
  }

  // --- pedaços de interface ----------------------------------------------

  function pill(text, kind) {
    return h('span', { class: 'pill' + (kind ? ' ' + kind : '') }, text);
  }

  function statusPill(c) {
    if (c.status === 'running') return h('span', { class: 'pill ok' }, h('i', { class: 'dot' }), 'em execução');
    if (c.status === 'created') return pill('criado', 'warn');
    var code = c.exit_code === null || c.exit_code === undefined ? '' : ' (código ' + c.exit_code + ')';
    return pill('parado' + code);
  }

  function statCard(o) {
    var val = h('div', { class: 'stat-value' });
    append(val, o.value);
    if (o.unit) val.appendChild(h('small', {}, o.unit));
    return h('div', { class: 'card stat' + (o.accent ? ' is-accent' : '') },
      h('div', { class: 'stat-top' },
        h('span', { class: 'micro-label' }, o.label),
        h('span', { class: 'stat-icon' }, icon(o.icon))),
      val,
      h('div', { class: 'stat-foot' }, o.sub));
  }

  function emptyState(iconName, title, text, hint) {
    return h('div', { class: 'card' },
      h('div', { class: 'empty' },
        h('div', { class: 'empty-icon' }, icon(iconName)),
        h('h3', {}, title),
        h('p', {}, text),
        hint ? h('p', { class: 'hint' }, hint) : null));
  }

  function tableCard(headers, rows, emptyNode) {
    if (!rows.length) return emptyNode;
    var thead = h('thead', null, h('tr', null, headers.map(function (hd) {
      return h('th', { class: hd.num ? 'num' : null }, hd.label);
    })));
    var tbody = h('tbody', null, rows);
    return h('div', { class: 'card flush' },
      h('div', { class: 'table-wrap' },
        h('table', null, thead, tbody)));
  }

  // --- visões -------------------------------------------------------------

  function renderOverview(d) {
    var info = d.info;
    var out = [];
    var running = d.containers.filter(function (c) { return c.status === 'running'; }).length;

    if (!info.runtime_available) {
      out.push(h('div', { class: 'banner' },
        h('div', null,
          h('strong', {}, 'Este sistema não roda contêineres. '),
          'O runtime do RustDock precisa do Linux (namespaces, cgroups e pivot_root). Aqui você pode ver e gerenciar imagens, volumes e redes; para rodar e construir contêineres use WSL2 ou uma máquina Linux com o mesmo armazenamento.')));
    } else if (info.rootless) {
      out.push(h('div', { class: 'banner' },
        h('div', null,
          h('strong', {}, 'Modo rootless. '),
          'Sem root, os contêineres usam a rede host ou none; redes bridge e -p precisam do binário rodando como root.')));
    }

    out.push(h('div', { class: 'stats' },
      statCard({ label: 'Contêineres', icon: 'box', accent: true, value: String(running), unit: '/ ' + d.containers.length, sub: running === 1 ? '1 em execução agora' : running + ' em execução agora' }),
      statCard({ label: 'Imagens', icon: 'layers', value: String(d.images.length), sub: 'locais, prontas para rodar' }),
      statCard({ label: 'Volumes', icon: 'volume', value: String(d.volumes.length), sub: d.volumes.filter(function (v) { return v.in_use > 0; }).length + ' em uso por contêineres' }),
      statCard({ label: 'Disco', icon: 'disk', value: d.df ? d.df.total_human : '—', sub: 'somando imagens, contêineres e volumes' })));

    // Contêineres recentes
    var recent = d.containers.slice(0, 6);
    var recentRows = recent.map(function (c) {
      return h('tr', null,
        h('td', null, h('div', { class: 'cell-main' },
          h('span', { class: 'strong' }, c.name),
          h('span', { class: 'mono dim' }, c.short_id))),
        h('td', null, c.image),
        h('td', null, statusPill(c)),
        h('td', { class: 'dim' }, c.created_rel || '—'));
    });
    var recentNode = recent.length
      ? h('div', { class: 'card flush' },
          h('div', { class: 'card-head' },
            h('h2', {}, 'Contêineres'),
            h('button', { class: 'btn ghost small', type: 'button', onclick: function () { setView('containers'); } }, 'Ver todos')),
          h('div', { class: 'table-wrap' }, h('table', null,
            h('thead', null, h('tr', null, h('th', {}, 'Nome'), h('th', {}, 'Imagem'), h('th', {}, 'Status'), h('th', {}, 'Criado'))),
            h('tbody', null, recentRows))))
      : emptyState('box', 'Nenhum contêiner ainda',
          'Crie um com rustdock run -d --name oi alpine:3.20 echo olá, ou use o assistente de build no terminal.');

    // Motor
    var engine = h('div', { class: 'card' },
      h('div', { class: 'card-head' },
        h('h2', {}, 'Motor e armazenamento'),
        pill('v' + info.version, 'accent')),
      h('dl', { class: 'kv' },
        h('dt', {}, 'Plataforma'), h('dd', {}, info.os + '/' + info.arch + (info.kernel ? ' · kernel ' + info.kernel : '')),
        h('dt', {}, 'Runtime'), h('dd', {}, info.runtime_available ? (info.runtime || 'Linux nativo') : (info.runtime || 'indisponível fora do Linux')),
        h('dt', {}, 'Rootless'), h('dd', {}, info.rootless ? 'sim (sem root)' : 'não (root)'),
        h('dt', {}, 'Cgroups'), h('dd', {}, info.cgroup || '—'),
        h('dt', {}, 'Commit'), h('dd', { class: 'mono' }, info.commit || 'dev'),
        h('dt', {}, 'Armazenamento'), h('dd', { class: 'mono' }, info.store)));
    engine.appendChild(h('div', { class: 'banner space-top' },
      h('div', null,
        h('strong', {}, 'Tudo fica neste computador. '),
        'O painel escuta só em endereço local e não manda dados para lugar nenhum. ',
        h('button', { class: 'btn ghost tiny', type: 'button', disabled: state.busy || null, onclick: function () { act('prune'); } }, 'Limpar parados e órfãos'))));

    out.push(h('div', { class: 'grid-2' }, recentNode, engine));
    return out;
  }

  function containerActions(c) {
    var running = c.status === 'running';
    var buttons = [];
    function b(label, action, cls, iconName) {
      return h('button', {
        class: 'btn tiny' + (cls ? ' ' + cls : ''), type: 'button',
        disabled: state.busy || null,
        title: label + ' ' + c.name,
        onclick: function () { act(action, c.id, c.name); }
      }, iconName ? icon(iconName) : null, label);
    }
    if (!running) buttons.push(b('Iniciar', 'start', '', 'play'));
    if (running) {
      buttons.push(b('Parar', 'stop', '', 'stop'));
      buttons.push(b('Reiniciar', 'restart', '', 'restart'));
    }
    buttons.push(h('button', {
      class: 'btn tiny', type: 'button', title: 'Ver logs de ' + c.name,
      onclick: function () { openLogs(c); }
    }, icon('logs'), 'Logs'));
    buttons.push(b('Remover', 'remove', 'danger', 'trash'));
    return h('div', { class: 'row-actions' }, buttons);
  }

  function renderContainers(d) {
    if (!d.containers.length) {
      return [emptyState('box', 'Nenhum contêiner ainda',
        'Rode uma imagem com rustdock run -d --name oi alpine:3.20 echo olá. Contêineres criados com rustdock create também aparecem aqui.',
        null)];
    }
    var rows = d.containers.map(function (c) {
      return h('tr', null,
        h('td', null, h('div', { class: 'cell-main' },
          h('span', { class: 'strong' }, c.name),
          h('span', { class: 'mono dim' }, c.short_id))),
        h('td', null, h('div', { class: 'cell-main' }, h('span', { class: 'clip', title: c.image }, c.image))),
        h('td', null, h('div', { class: 'cell-main' },
          c.command_short ? h('span', { class: 'cmd clip', title: c.command }, c.command_short) : h('span', { class: 'dim' }, '—'),
          c.ports && c.ports.length ? h('span', { class: 'cell-sub mono' }, c.ports.join(', ')) : null)),
        h('td', null, statusPill(c), c.error ? h('span', { class: 'cell-sub dim', title: c.error }, c.error) : null),
        h('td', { title: c.created_nice }, c.created_rel || '—'),
        h('td', null, containerActions(c))));
    });
    return [tableCard([
      { label: 'Contêiner' }, { label: 'Imagem' }, { label: 'Comando e portas' }, { label: 'Status' }, { label: 'Criado' }, { label: 'Ações', num: true }
    ], rows)];
  }

  function renderImages(d) {
    if (!d.images.length) {
      return [emptyState('layers', 'Nenhuma imagem local',
        'Baixe uma com rustdock pull alpine:3.20 ou construa a sua com rustdock build -t minha/app:1.0 .')];
    }
    var rows = d.images.map(function (im) {
      return h('tr', null,
        h('td', null, h('div', { class: 'cell-main' },
          h('span', { class: 'strong' }, im.repository + ':' + im.tag),
          h('span', { class: 'mono dim' }, im.short_id))),
        h('td', { class: 'num' }, im.size_human),
        h('td', { class: 'num' }, String(im.layers)),
        h('td', { class: 'dim' }, im.platform || '—'),
        h('td', { title: im.created || '' }, im.created_rel || '—'));
    });
    return [tableCard([
      { label: 'Imagem' }, { label: 'Tamanho', num: true }, { label: 'Camadas', num: true }, { label: 'Plataforma' }, { label: 'Criada' }
    ], rows)];
  }

  function renderVolumes(d) {
    if (!d.volumes.length) {
      return [emptyState('volume', 'Nenhum volume ainda',
        'Crie um com rustdock volume create dados ou monte com -v nome:/caminho dentro do contêiner.')];
    }
    var rows = d.volumes.map(function (v) {
      return h('tr', null,
        h('td', null, h('div', { class: 'cell-main' },
          h('span', { class: 'strong' }, v.name),
          v.anonymous ? h('span', { class: 'cell-sub' }, 'anônimo') : null)),
        h('td', { class: 'num' }, v.size_human),
        h('td', null, v.in_use > 0 ? pill(v.in_use + (v.in_use === 1 ? ' contêiner' : ' contêineres'), 'accent') : pill('sem uso')),
        h('td', { class: 'dim' }, v.created_rel || '—'));
    });
    return [tableCard([
      { label: 'Volume' }, { label: 'Tamanho', num: true }, { label: 'Em uso' }, { label: 'Criado' }
    ], rows)];
  }

  function renderNetworks(d) {
    if (!d.networks.length) {
      return [emptyState('globe', 'Nenhuma rede', 'Crie uma com rustdock network create minha-rede.')];
    }
    var rows = d.networks.map(function (n) {
      return h('tr', null,
        h('td', null, h('div', { class: 'cell-main' },
          h('span', { class: 'strong' }, n.name),
          n.builtin ? h('span', { class: 'cell-sub' }, 'embutida') : null)),
        h('td', null, pill(n.kind, n.kind === 'bridge' ? 'accent' : '')),
        h('td', { class: 'mono' }, n.subnet || '—'),
        h('td', { class: 'mono' }, n.gateway || '—'),
        h('td', { class: 'num' }, String(n.containers)));
    });
    return [tableCard([
      { label: 'Rede' }, { label: 'Tipo' }, { label: 'Sub-rede' }, { label: 'Gateway' }, { label: 'Contêineres', num: true }
    ], rows)];
  }

  // --- render -------------------------------------------------------------

  function render() {
    var d = state.data;
    if (!d) return;
    var v = state.view;
    $('view-title').textContent = VIEWS[v][0];
    $('view-sub').textContent = VIEWS[v][1];
    $('count-containers').textContent = String(d.containers.length);
    $('count-images').textContent = String(d.images.length);
    $('count-volumes').textContent = String(d.volumes.length);
    $('count-networks').textContent = String(d.networks.length);
    $('side-version').textContent = 'Open RustDock v' + d.info.version + ' · commit ' + (d.info.commit || 'dev');

    $('engine-pill').textContent = d.info.runtime_available ? 'Linux ativo' : 'só imagens';
    $('engine-pill').className = 'pill ' + (d.info.runtime_available ? 'ok' : 'warn');

    var nodes;
    if (v === 'containers') nodes = renderContainers(d);
    else if (v === 'images') nodes = renderImages(d);
    else if (v === 'volumes') nodes = renderVolumes(d);
    else if (v === 'networks') nodes = renderNetworks(d);
    else nodes = renderOverview(d);

    var view = $('view');
    view.replaceChildren.apply(view, nodes);
  }

  function setView(v) {
    if (!VIEWS[v]) return;
    state.view = v;
    Array.prototype.forEach.call(document.querySelectorAll('.nav-item'), function (b) {
      b.classList.toggle('is-active', b.getAttribute('data-view') === v);
    });
    render();
    var view = $('view');
    view.classList.remove('anim');
    void view.offsetWidth;
    view.classList.add('anim');
  }

  // --- logs ---------------------------------------------------------------

  function fetchLogs(scrollToEnd) {
    if (!state.logsKey) return;
    var key = state.logsKey;
    var body = $('modal-body');
    fetch('/api/logs?key=' + encodeURIComponent(key) + '&tail=400', { cache: 'no-store' })
      .then(function (r) {
        if (!r.ok) return r.json().then(function (j) { throw new Error(j.error || ('HTTP ' + r.status)); });
        return r.text();
      })
      .then(function (text) {
        if (state.logsKey !== key) return;
        var atEnd = body.scrollTop + body.clientHeight >= body.scrollHeight - 24;
        body.textContent = text;
        if (scrollToEnd || atEnd) body.scrollTop = body.scrollHeight;
      })
      .catch(function (e) {
        if (state.logsKey !== key) return;
        body.textContent = 'Não deu para ler os logs: ' + (e && e.message ? e.message : String(e));
      });
  }

  function openLogs(c) {
    state.logsKey = c.id;
    state.logsName = c.name;
    $('modal-title').textContent = c.name + ' · ' + c.short_id;
    $('modal-hint').textContent = 'Últimas 400 linhas de saída padrão e de erro juntas; atualiza sozinho a cada 2 s.';
    $('modal-body').textContent = '';
    $('modal').hidden = false;
    document.body.style.overflow = 'hidden';
    fetchLogs(true);
    if (state.logTimer) clearInterval(state.logTimer);
    state.logTimer = setInterval(function () { if (!document.hidden) fetchLogs(false); }, 2000);
    $('modal-close').focus();
  }

  function closeLogs() {
    state.logsKey = null;
    $('modal').hidden = true;
    document.body.style.overflow = '';
    if (state.logTimer) { clearInterval(state.logTimer); state.logTimer = null; }
  }

  // --- início -------------------------------------------------------------

  function init() {
    initTheme();
    Array.prototype.forEach.call(document.querySelectorAll('.nav-item'), function (b) {
      b.addEventListener('click', function () { setView(b.getAttribute('data-view')); });
    });
    $('refresh').addEventListener('click', function () { refresh().then(function () { toast('Estado atualizado'); }); });
    $('modal-close').addEventListener('click', closeLogs);
    $('modal-reload').addEventListener('click', function () { fetchLogs(true); });
    $('modal').addEventListener('click', function (e) { if (e.target === $('modal')) closeLogs(); });
    document.addEventListener('keydown', function (e) {
      if (e.key === 'Escape' && !$('modal').hidden) closeLogs();
    });
    document.addEventListener('visibilitychange', function () { if (!document.hidden) refresh(); });

    refresh();
    setInterval(function () {
      if (document.hidden || state.busy) return;
      refresh();
    }, 4000);
  }

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
  else init();
})();
