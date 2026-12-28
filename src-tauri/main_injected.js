(function () {
  if (window.top !== window) return;

  var invoke = function (cmd, args) {
    try {
      if (window.__TAURI__ && window.__TAURI__.core && typeof window.__TAURI__.core.invoke === 'function') {
        return window.__TAURI__.core.invoke(cmd, args);
      }
    } catch (_) {}
    return Promise.reject(new Error('Tauri API is not ready'));
  };

  // Track network activity so that closing the window can wait for sync to settle.
  var net = { fetches: 0, last: Date.now() };
  var origFetch = window.fetch;
  if (typeof origFetch === 'function') {
    window.fetch = function () {
      var args = arguments;
      var self = this;
      net.fetches += 1;
      net.last = Date.now();
      var result;
      try {
        result = origFetch.apply(self, args);
      } catch (err) {
        net.fetches = Math.max(0, net.fetches - 1);
        throw err;
      }
      var url = '';
      try {
        var input = args[0];
        url = typeof input === 'string' ? input : input && input.url ? input.url : '';
      } catch (_) {}
      var promise = Promise.resolve(result);
      if (url.indexOf('/sync') !== -1) {
        promise = promise.then(function (response) {
          try {
            if (response && response.ok && typeof response.clone === 'function') {
              response
                .clone()
                .json()
                .then(function (data) {
                  try {
                    var unread = 0;
                    var rooms = data && data.rooms && data.rooms.join ? data.rooms.join : {};
                    Object.keys(rooms).forEach(function (roomId) {
                      var counts = rooms[roomId] && rooms[roomId].unread_notifications;
                      if (counts) {
                        unread += (counts.notification_count || 0) + (counts.highlight_count || 0);
                      }
                    });
                    invoke('set_unread', { unread: unread > 0 }).catch(function () {});
                  } catch (_) {}
                })
                .catch(function () {});
            }
          } catch (_) {}
          return response;
        });
      }
      return promise.finally(function () {
        net.fetches = Math.max(0, net.fetches - 1);
        net.last = Date.now();
      });
    };
  }
  if (window.XMLHttpRequest && window.XMLHttpRequest.prototype) {
    var origSend = window.XMLHttpRequest.prototype.send;
    window.XMLHttpRequest.prototype.send = function () {
      var xhr = this;
      net.fetches += 1;
      net.last = Date.now();
      try {
        xhr.addEventListener(
          'loadend',
          function () {
            net.fetches = Math.max(0, net.fetches - 1);
            net.last = Date.now();
          },
          { once: true }
        );
      } catch (_) {}
      return origSend.apply(this, arguments);
    };
  }
  var OrigWebSocket = window.WebSocket;
  if (typeof OrigWebSocket === 'function') {
    window.WebSocket = new Proxy(OrigWebSocket, {
      construct: function (target, args) {
        var ws = new target(...args);
        net.last = Date.now();
        try {
          ws.addEventListener('message', function () {
            net.last = Date.now();
          });
          ws.addEventListener('close', function () {
            net.last = Date.now();
          });
        } catch (_) {}
        return ws;
      },
    });
  }

  window.addEventListener('cinny-vault-sync-start', function () {
    var started = Date.now();
    var tick = function () {
      var now = Date.now();
      var elapsed = now - started;
      if (elapsed >= 1200 && net.fetches === 0 && now - net.last >= 700) {
        invoke('sync_complete').catch(function () {});
      } else if (elapsed >= 6500) {
        invoke('sync_complete').catch(function () {});
      } else {
        setTimeout(tick, 150);
      }
    };
    tick();
  });

  // Admin-only vault management page.
  var isAdmin = false;
  var adminButton = null;
  var adminPanel = null;
  var slotListEl = null;
  var statusEl = null;
  var currentSlots = [];
  var activeId = '';

  var css = [
    '#cinny-vault-admin-button{position:fixed;left:14px;bottom:14px;z-index:2147483000;height:32px;padding:0 14px;border-radius:6px;border:1px solid #52525b;background:#27272a;color:#fafafa;font:500 13px/1 Inter,ui-sans-serif,system-ui,-apple-system,"Segoe UI",sans-serif;cursor:pointer;box-shadow:0 1px 2px rgba(0,0,0,.25);opacity:.82}',
    '#cinny-vault-admin-button:hover{opacity:1;background:#323236}',
    '#cinny-vault-admin-page{position:fixed;inset:0;z-index:2147483001;background:#18181b;color:#fafafa;font:14px/1.45 Inter,ui-sans-serif,system-ui,-apple-system,"Segoe UI",sans-serif;overflow:auto;padding:32px 24px;box-sizing:border-box;text-align:left}',
    '#cinny-vault-admin-page *{box-sizing:border-box}',
    '#cinny-vault-admin-page .vp-wrap{max-width:760px;margin:0 auto}',
    '#cinny-vault-admin-page .vp-head{display:flex;align-items:center;justify-content:space-between;margin-bottom:28px;gap:16px}',
    '#cinny-vault-admin-page h1{font-size:22px;font-weight:600;margin:0;letter-spacing:-.2px}',
    '#cinny-vault-admin-page h2{font-size:15px;font-weight:600;margin:0 0 12px}',
    '#cinny-vault-admin-page .vp-close{width:auto;height:34px;padding:0 14px;border-radius:6px;border:1px solid #3f3f46;background:transparent;color:#d4d4d8;font:inherit;font-size:13px;cursor:pointer}',
    '#cinny-vault-admin-page .vp-close:hover{background:#27272a;color:#fafafa}',
    '#cinny-vault-admin-page .vp-card{border:1px solid #3f3f46;border-radius:10px;padding:18px;margin-bottom:22px;background:#1f1f23}',
    '#cinny-vault-admin-page .vp-row{display:flex;align-items:center;gap:12px;padding:12px 0;border-bottom:1px solid #2e2e33;flex-wrap:wrap}',
    '#cinny-vault-admin-page .vp-row:last-child{border-bottom:0}',
    '#cinny-vault-admin-page .vp-row-main{flex:1 1 260px;min-width:0;display:flex;flex-direction:column;gap:5px}',
    '#cinny-vault-admin-page .vp-label-input{width:100%;height:40px;border-radius:6px;font:inherit;padding:0 12px;background:transparent;border:1px solid #52525b;color:#fafafa}',
    '#cinny-vault-admin-page .vp-label-input:focus-visible{outline:none;border-color:#a1a1aa;box-shadow:0 0 0 3px #a1a1aa55}',
    '#cinny-vault-admin-page .vp-meta{font-size:12px;color:#a1a1aa;display:flex;gap:8px;align-items:center;flex-wrap:wrap}',
    '#cinny-vault-admin-page .vp-badge{font-size:11px;border:1px solid #52525b;border-radius:999px;padding:1px 8px;color:#d4d4d8;background:#27272a}',
    '#cinny-vault-admin-page .vp-badge.admin{border-color:#a1a1aa;color:#fafafa}',
    '#cinny-vault-admin-page .vp-actions{display:flex;gap:8px;flex-wrap:wrap;justify-content:flex-end}',
    '#cinny-vault-admin-page button.vp-btn{height:34px;padding:0 12px;border-radius:6px;border:1px solid #52525b;background:transparent;color:#e4e4e7;font:inherit;font-size:13px;cursor:pointer;white-space:nowrap}',
    '#cinny-vault-admin-page button.vp-btn:hover{background:#27272a;color:#fafafa}',
    '#cinny-vault-admin-page button.vp-btn.primary{background:#fafafa;color:#18181b;border-color:#fafafa;font-weight:500}',
    '#cinny-vault-admin-page button.vp-btn.primary:hover{background:#e4e4e7}',
    '#cinny-vault-admin-page button.vp-btn:disabled{opacity:.5;cursor:default}',
    '#cinny-vault-admin-page .vp-form{display:flex;gap:10px;align-items:center;flex-wrap:wrap}',
    '#cinny-vault-admin-page input.vp-input{height:40px;border-radius:6px;font:inherit;padding:0 12px;background:transparent;border:1px solid #52525b;color:#fafafa;min-width:0;flex:1 1 170px}',
    '#cinny-vault-admin-page input.vp-input::placeholder{color:#a1a1aa}',
    '#cinny-vault-admin-page input.vp-input:focus-visible{outline:none;border-color:#a1a1aa;box-shadow:0 0 0 3px #a1a1aa55}',
    '#cinny-vault-admin-page .vp-rekey{margin-top:8px;display:flex;gap:8px;flex-wrap:wrap;width:100%}',
    '#cinny-vault-admin-page .vp-rekey input{flex:1 1 160px;height:36px}',
    '#cinny-vault-admin-page .vp-status{font-size:12px;color:#a1a1aa;min-height:18px;margin-top:8px}',
    '#cinny-vault-admin-page .vp-hint{font-size:12px;color:#a1a1aa;margin:10px 0 0}',
    '#cinny-vault-admin-page .vp-empty{color:#a1a1aa;font-size:13px;padding:6px 0}',
  ].join('\n');

  function injectAdminStyle() {
    if (document.getElementById('cinny-vault-admin-style')) return;
    var style = document.createElement('style');
    style.id = 'cinny-vault-admin-style';
    style.textContent = css;
    (document.head || document.documentElement).appendChild(style);
  }

  function ensureAdminButton() {
    if (!isAdmin || !document.body) return;
    if (adminButton && document.body.contains(adminButton)) return;
    injectAdminStyle();
    adminButton = document.createElement('button');
    adminButton.id = 'cinny-vault-admin-button';
    adminButton.type = 'button';
    adminButton.textContent = 'Vault';
    adminButton.title = 'Vault accounts';
    adminButton.addEventListener('click', openAdminPanel);
    document.body.appendChild(adminButton);
  }

  function setStatus(message) {
    if (statusEl) statusEl.textContent = message || '';
  }

  function el(tag, attrs, text) {
    var node = document.createElement(tag);
    if (attrs) {
      Object.keys(attrs).forEach(function (key) {
        if (key === 'className') node.className = attrs[key];
        else if (key === 'type') node.type = attrs[key];
        else if (key === 'placeholder') node.placeholder = attrs[key];
        else if (key === 'value') node.value = attrs[key];
        else if (key === 'title') node.title = attrs[key];
        else if (key === 'disabled') node.disabled = !!attrs[key];
      });
    }
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function renderSlots() {
    if (!slotListEl) return;
    slotListEl.textContent = '';
    if (!currentSlots || currentSlots.length === 0) {
      slotListEl.appendChild(el('div', { className: 'vp-empty' }, 'No accounts yet.'));
      return;
    }
    currentSlots.forEach(function (slot) {
      var row = el('div', { className: 'vp-row' });
      var main = el('div', { className: 'vp-row-main' });
      var labelInput = el('input', {
        className: 'vp-label-input',
        type: 'text',
        value: slot.label || '',
        title: 'Account label',
      });
      labelInput.setAttribute('aria-label', 'Account label');
      labelInput.addEventListener('change', function () {
        var newLabel = labelInput.value.trim();
        if (!newLabel) {
          labelInput.value = slot.label || '';
          return;
        }
        invoke('admin_rename_slot', { id: slot.id, label: newLabel })
          .then(function () {
            slot.label = newLabel;
            setStatus('Label updated.');
            refreshSlots();
          })
          .catch(function (err) {
            setStatus(String(err));
            labelInput.value = slot.label || '';
          });
      });
      main.appendChild(labelInput);

      var meta = el('div', { className: 'vp-meta' });
      var badge = el(
        'span',
        { className: 'vp-badge' + (slot.is_admin ? ' admin' : '') },
        slot.is_admin ? 'Admin' : 'Standard'
      );
      meta.appendChild(badge);
      if (slot.id === activeId) {
        meta.appendChild(el('span', { className: 'vp-badge' }, 'Active'));
      }
      main.appendChild(meta);

      var actions = el('div', { className: 'vp-actions' });
      var passBtn = el('button', { className: 'vp-btn', type: 'button' }, 'Passphrase');
      var removeBtn = null;
      if (!slot.is_admin) {
        removeBtn = el('button', { className: 'vp-btn', type: 'button' }, 'Remove');
      }
      actions.appendChild(passBtn);
      if (removeBtn) actions.appendChild(removeBtn);

      var rekeyRow = el('div', { className: 'vp-rekey' });
      rekeyRow.style.display = 'none';
      var oldInput = null;
      if (slot.id !== activeId) {
        oldInput = el('input', {
          className: 'vp-input',
          type: 'password',
          placeholder: 'Current passphrase',
        });
        rekeyRow.appendChild(oldInput);
      }
      var newInput = el('input', {
        className: 'vp-input',
        type: 'password',
        placeholder: 'New passphrase',
      });
      var savePassBtn = el('button', { className: 'vp-btn primary', type: 'button' }, 'Save');
      var cancelPassBtn = el('button', { className: 'vp-btn', type: 'button' }, 'Cancel');
      rekeyRow.appendChild(newInput);
      rekeyRow.appendChild(savePassBtn);
      rekeyRow.appendChild(cancelPassBtn);

      passBtn.addEventListener('click', function () {
        rekeyRow.style.display = rekeyRow.style.display === 'none' ? 'flex' : 'none';
        if (rekeyRow.style.display === 'flex') {
          (oldInput || newInput).focus();
        }
      });
      cancelPassBtn.addEventListener('click', function () {
        rekeyRow.style.display = 'none';
        if (oldInput) oldInput.value = '';
        newInput.value = '';
      });
      savePassBtn.addEventListener('click', function () {
        var newPass = newInput.value;
        var oldPass = oldInput ? oldInput.value : '';
        if (!newPass) {
          setStatus('Enter a new passphrase.');
          return;
        }
        savePassBtn.disabled = true;
        setStatus('Updating passphrase…');
        var request;
        if (slot.id === activeId) {
          request = invoke('admin_change_own_passphrase', { newpass: newPass });
        } else {
          request = invoke('admin_rekey_slot', {
            id: slot.id,
            old: oldPass,
            newpass: newPass,
          });
        }
        request
          .then(function () {
            if (oldInput) oldInput.value = '';
            newInput.value = '';
            rekeyRow.style.display = 'none';
            setStatus('Passphrase updated.');
          })
          .catch(function (err) {
            setStatus(String(err));
          })
          .finally(function () {
            savePassBtn.disabled = false;
          });
      });

      if (removeBtn) {
        removeBtn.addEventListener('click', function () {
          if (!window.confirm('Remove this account slot and its encrypted data?')) return;
          removeBtn.disabled = true;
          invoke('admin_delete_slot', { id: slot.id })
            .then(function () {
              setStatus('Account removed.');
              refreshSlots();
            })
            .catch(function (err) {
              setStatus(String(err));
              removeBtn.disabled = false;
            });
        });
      }

      row.appendChild(main);
      row.appendChild(actions);
      row.appendChild(rekeyRow);
      slotListEl.appendChild(row);
    });
  }

  function refreshSlots() {
    return invoke('admin_list_slots')
      .then(function (data) {
        currentSlots = (data && data.slots) || [];
        activeId = (data && data.active_id) || '';
        renderSlots();
      })
      .catch(function (err) {
        setStatus(String(err));
      });
  }

  function renderAdminPanel() {
    adminPanel.innerHTML = '';
    var wrap = el('div', { className: 'vp-wrap' });
    var head = el('div', { className: 'vp-head' });
    head.appendChild(el('h1', null, 'Vault accounts'));
    var closeBtn = el('button', { className: 'vp-close', type: 'button' }, 'Close');
    closeBtn.addEventListener('click', closeAdminPanel);
    head.appendChild(closeBtn);
    wrap.appendChild(head);

    var listCard = el('div', { className: 'vp-card' });
    listCard.appendChild(el('h2', null, 'Passphrase mappings'));
    slotListEl = el('div');
    listCard.appendChild(slotListEl);
    wrap.appendChild(listCard);

    var addCard = el('div', { className: 'vp-card' });
    addCard.appendChild(el('h2', null, 'Add account'));
    var addForm = el('div', { className: 'vp-form' });
    var addLabel = el('input', {
      className: 'vp-input',
      type: 'text',
      placeholder: 'Label',
    });
    addLabel.setAttribute('aria-label', 'Account label');
    var addPass = el('input', {
      className: 'vp-input',
      type: 'password',
      placeholder: 'Passphrase',
    });
    addPass.setAttribute('aria-label', 'Passphrase');
    var addBtn = el('button', { className: 'vp-btn primary', type: 'button' }, 'Add account');
    addForm.appendChild(addLabel);
    addForm.appendChild(addPass);
    addForm.appendChild(addBtn);
    addCard.appendChild(addForm);
    addCard.appendChild(
      el(
        'p',
        { className: 'vp-hint' },
        'Each passphrase opens its own encrypted profile. Lock and unlock with the new passphrase to sign into that Matrix account.'
      )
    );
    statusEl = el('div', { className: 'vp-status' });
    addCard.appendChild(statusEl);
    wrap.appendChild(addCard);

    addBtn.addEventListener('click', function () {
      var label = addLabel.value.trim() || 'Account';
      var pass = addPass.value;
      if (!pass) {
        setStatus('Enter a passphrase.');
        return;
      }
      addBtn.disabled = true;
      setStatus('Creating encrypted account slot…');
      invoke('admin_create_slot', { label: label, passphrase: pass })
        .then(function () {
          addLabel.value = '';
          addPass.value = '';
          setStatus('Account added. Lock and unlock with its passphrase to sign in.');
          refreshSlots();
        })
        .catch(function (err) {
          setStatus(String(err));
        })
        .finally(function () {
          addBtn.disabled = false;
        });
    });

    adminPanel.appendChild(wrap);
  }

  function openAdminPanel() {
    if (!isAdmin || !document.body) return;
    if (adminPanel && document.body.contains(adminPanel)) {
      refreshSlots();
      return;
    }
    injectAdminStyle();
    adminPanel = document.createElement('div');
    adminPanel.id = 'cinny-vault-admin-page';
    renderAdminPanel();
    document.body.appendChild(adminPanel);
    refreshSlots();
  }

  function closeAdminPanel() {
    if (adminPanel && adminPanel.parentNode) adminPanel.parentNode.removeChild(adminPanel);
    adminPanel = null;
    statusEl = null;
    slotListEl = null;
  }

  document.addEventListener('keydown', function (event) {
    if (event.key === 'Escape' && adminPanel) closeAdminPanel();
  });

  function initAdminGate() {
    invoke('session_info')
      .then(function (info) {
        isAdmin = !!(info && info.is_admin);
        if (isAdmin) {
          if (document.body) ensureAdminButton();
          else document.addEventListener('DOMContentLoaded', ensureAdminButton, { once: true });
        }
      })
      .catch(function () {
        setTimeout(initAdminGate, 400);
      });
  }
  setTimeout(initAdminGate, 250);
})();
