const PAGE_TEMPLATE: &str = r##"<div id="simklConfigPage" data-role="page" class="page type-interior pluginConfigurationPage">
  <div data-role="content">
    <div class="content-primary">
      <h1>__NAME__</h1>

      <section class="verticalSection">
        <h2 class="sectionTitle">User</h2>
        <div class="inputContainer">
          <label class="inputLabel" for="simklUserSelector">Ferrofin user</label>
          <select is="emby-select" id="simklUserSelector" class="emby-select"></select>
          <div class="fieldDescription">Each user has their own Simkl connection, scrobbling preferences and import state.</div>
        </div>
      </section>

      <section class="verticalSection">
        <h2 class="sectionTitle">Simkl account</h2>
        <div id="simklAccountStatus" class="fieldDescription">Checking connection…</div>
        <div id="simklDeviceCode" class="fieldDescription" style="display:none">
          <p>Open <a id="simklVerifyLink" href="#" target="_blank" rel="noopener"></a> and enter this code:</p>
          <h2 id="simklUserCode"></h2>
          <button is="emby-button" type="button" id="simklCancelLogin" class="raised"><span>Cancel</span></button>
        </div>
        <div class="paperList">
          <button is="emby-button" type="button" id="simklConnect" class="raised"><span>Connect Simkl account</span></button>
          <button is="emby-button" type="button" id="simklDisconnect" class="raised"><span>Disconnect</span></button>
        </div>
      </section>

      <section class="verticalSection">
        <h2 class="sectionTitle">Scrobbling and sync</h2>
        <form id="simklSettingsForm">
          <div class="checkboxContainer checkboxContainer-withDescription">
            <label class="emby-checkbox-label">
              <input is="emby-checkbox" type="checkbox" id="simklScrobbleMovies" />
              <span>Scrobble movies</span>
            </label>
          </div>
          <div class="checkboxContainer checkboxContainer-withDescription">
            <label class="emby-checkbox-label">
              <input is="emby-checkbox" type="checkbox" id="simklScrobbleShows" />
              <span>Scrobble TV shows and anime</span>
            </label>
          </div>
          <div class="checkboxContainer checkboxContainer-withDescription">
            <label class="emby-checkbox-label">
              <input is="emby-checkbox" type="checkbox" id="simklAllowRewatch" />
              <span>Record rewatches (requires Simkl Pro)</span>
            </label>
          </div>
          <div class="inputContainer">
            <label class="inputLabel" for="simklMinLength">Minimum length to scrobble (minutes)</label>
            <input is="emby-input" id="simklMinLength" type="number" min="0" step="1" />
          </div>
          <div class="checkboxContainer checkboxContainer-withDescription">
            <label class="emby-checkbox-label">
              <input is="emby-checkbox" type="checkbox" id="simklAutoImport" />
              <span>Import watch history on a schedule</span>
            </label>
          </div>
          <div class="inputContainer">
            <label class="inputLabel" for="simklAutoImportHours">Automatic import interval (hours)</label>
            <input is="emby-input" id="simklAutoImportHours" type="number" min="1" step="1" />
          </div>
          <button is="emby-button" type="submit" class="raised button-submit block"><span>Save</span></button>
        </form>
      </section>

      <section class="verticalSection">
        <h2 class="sectionTitle">Watch history import</h2>
        <div id="simklImportStatus" class="fieldDescription">Loading import status…</div>
        <div class="paperList">
          <button is="emby-button" type="button" id="simklImportChanges" class="raised"><span>Import changes since last import</span></button>
          <button is="emby-button" type="button" id="simklImportFull" class="raised"><span>Import full history</span></button>
          <button is="emby-button" type="button" id="simklImportReset" class="raised"><span>Reset and re-import</span></button>
        </div>
      </section>
    </div>
  </div>
  <script type="text/javascript">
  (function () {
    var pluginId = '__PLUGIN_ID__';
    var page = document.querySelector('#simklConfigPage');

    function normalizeGuid(value) {
      var hex = String(value || '').toLowerCase().replace(/[^0-9a-f]/g, '');
      if (hex.length === 32) {
        return hex.slice(0, 8) + '-' + hex.slice(8, 12) + '-' + hex.slice(12, 16) + '-' +
          hex.slice(16, 20) + '-' + hex.slice(20);
      }
      return String(value || '').trim().toLowerCase();
    }

    var selectedUserId = '';

    function dashboardUserId() {
      if (window.ApiClient && typeof window.ApiClient.getCurrentUserId === 'function') {
        return window.ApiClient.getCurrentUserId();
      }
      if (window.Dashboard && typeof window.Dashboard.getCurrentUserId === 'function') {
        return window.Dashboard.getCurrentUserId();
      }
      return '';
    }

    function currentUserId() {
      return selectedUserId || dashboardUserId();
    }

    function loadUsers() {
      if (!window.ApiClient || typeof window.ApiClient.getUsers !== 'function') {
        selectedUserId = normalizeGuid(dashboardUserId());
        return Promise.resolve();
      }
      return window.ApiClient.getUsers().then(function (users) {
        var select = element('simklUserSelector');
        var initial = normalizeGuid(dashboardUserId());
        select.innerHTML = '';
        (users || []).forEach(function (user) {
          var option = document.createElement('option');
          option.value = normalizeGuid(user.Id);
          option.textContent = user.Name || option.value;
          select.appendChild(option);
        });
        if (!select.options.length) {
          selectedUserId = initial;
          return;
        }
        var matching = Array.prototype.some.call(select.options, function (option) {
          return option.value === initial;
        });
        select.value = matching ? initial : select.options[0].value;
        selectedUserId = select.value;
      }).catch(function () {
        selectedUserId = normalizeGuid(dashboardUserId());
      });
    }

    function applyUserRow(row) {
      element('simklScrobbleMovies').checked = row.scrobbleMovies !== false;
      element('simklScrobbleShows').checked = row.scrobbleShows !== false;
      element('simklAllowRewatch').checked = row.allowRewatch === true;
      element('simklMinLength').value = row.minLength == null ? 5 : row.minLength;
      element('simklAutoImport').checked = row.autoImport === true;
      element('simklAutoImportHours').value = row.autoImportHours == null ? 24 : row.autoImportHours;
    }

    function apiUrl(path, userId) {
      var separator = path.indexOf('?') === -1 ? '?' : '&';
      return window.ApiClient.getUrl('Plugins/' + pluginId + '/web/' + path + separator + 'userId=' + encodeURIComponent(userId));
    }

    function apiRequest(method, path, userId) {
      return window.ApiClient.ajax({
        type: method,
        url: apiUrl(path, userId),
        dataType: 'json'
      });
    }

    function element(id) {
      return page.querySelector('#' + id);
    }

    function formatTime(epoch) {
      if (!epoch) {
        return 'never';
      }
      return new Date(epoch * 1000).toLocaleString();
    }

    function loadPluginConfig() {
      return window.ApiClient.getPluginConfiguration(pluginId);
    }

    function loadUserRow() {
      var userId = normalizeGuid(currentUserId());
      return loadPluginConfig().then(function (config) {
        var users = config.userConfigs || [];
        var row = users.filter(function (entry) {
          return normalizeGuid(entry.id) === userId;
        })[0];
        return { config: config, row: row || {} };
      });
    }

    var pollTimer = null;

    function stopPolling() {
      if (pollTimer) {
        clearInterval(pollTimer);
        pollTimer = null;
      }
    }

    function showDeviceCode(result) {
      if (!result || result.status !== 'pending') {
        element('simklDeviceCode').style.display = 'none';
        return;
      }
      element('simklDeviceCode').style.display = '';
      element('simklUserCode').textContent = result.userCode;
      var link = element('simklVerifyLink');
      link.href = result.verificationUriComplete || result.verificationUri;
      link.textContent = result.verificationUri || result.verificationUriComplete;
    }

    function refreshAccount() {
      var userId = currentUserId();
      return apiRequest('GET', 'account', userId).then(function (account) {
        var status = element('simklAccountStatus');
        if (account.connected) {
          var label = account.name || 'Simkl user';
          if (account.plan) {
            label += ' (' + account.plan + ')';
          }
          status.textContent = 'Connected as ' + label;
          element('simklConnect').style.display = 'none';
          element('simklDisconnect').style.display = '';
        } else {
          status.textContent = account.error || 'Not connected';
          element('simklConnect').style.display = '';
          element('simklDisconnect').style.display = 'none';
        }
      }).catch(function (error) {
        element('simklAccountStatus').textContent = 'Could not load account status';
        console.warn(error);
      });
    }

    function refreshImportStatus() {
      var userId = currentUserId();
      return apiRequest('GET', 'import/status', userId).then(function (status) {
        var text = status.error || status.message || 'No import has run yet.';
        text += ' Last import: ' + formatTime(status.lastImportAt) + '.';
        if (status.lastAutoRunAt) {
          text += ' Last automatic run: ' + formatTime(status.lastAutoRunAt) + '.';
        }
        element('simklImportStatus').textContent = text;
      }).catch(function (error) {
        element('simklImportStatus').textContent = 'Could not load import status';
        console.warn(error);
      });
    }

    function pollDevice(userId) {
      apiRequest('POST', 'oauth/device/poll', userId).then(function (result) {
        if (result.status === 'pending') {
          showDeviceCode(result);
          return;
        }
        if (result.status === 'slow_down') {
          showDeviceCode(result);
          stopPolling();
          pollTimer = setInterval(function () { pollDevice(userId); }, Math.max(5, result.intervalSeconds || 5) * 1000);
          return;
        }
        stopPolling();
        showDeviceCode(null);
        if (result.status === 'connected' || result.status === 'complete') {
          refreshAccount();
        } else {
          element('simklAccountStatus').textContent = result.message || 'Login failed';
        }
      }).catch(function (error) {
        stopPolling();
        console.warn(error);
      });
    }

    page.addEventListener('pageshow', function () {
      window.Dashboard.showLoadingMsg();
      loadUsers().then(loadUserRow).then(function (loaded) {
        applyUserRow(loaded.row);
        return Promise.all([refreshAccount(), refreshImportStatus()]);
      }).catch(function (error) {
        window.Dashboard.processErrorResponse(error);
      }).finally(function () {
        window.Dashboard.hideLoadingMsg();
      });
    });

    element('simklUserSelector').addEventListener('change', function () {
      selectedUserId = normalizeGuid(this.value);
      stopPolling();
      showDeviceCode(null);
      loadUserRow().then(function (loaded) {
        applyUserRow(loaded.row);
        return Promise.all([refreshAccount(), refreshImportStatus()]);
      }).catch(function (error) {
        window.Dashboard.processErrorResponse(error);
      });
    });

    page.addEventListener('pagehide', stopPolling);

    element('simklConnect').addEventListener('click', function () {
      var userId = currentUserId();
      window.Dashboard.showLoadingMsg();
      apiRequest('POST', 'oauth/device/start', userId).then(function (result) {
        window.Dashboard.hideLoadingMsg();
        if (result.status !== 'pending') {
          element('simklAccountStatus').textContent = result.message || 'Could not start login';
          return;
        }
        showDeviceCode(result);
        element('simklAccountStatus').textContent = 'Waiting for you to authorize the code…';
        stopPolling();
        var interval = Math.max(5, result.intervalSeconds || 5) * 1000;
        pollTimer = setInterval(function () { pollDevice(userId); }, interval);
      }).catch(function (error) {
        window.Dashboard.hideLoadingMsg();
        window.Dashboard.processErrorResponse(error);
      });
    });

    element('simklCancelLogin').addEventListener('click', function () {
      var userId = currentUserId();
      stopPolling();
      showDeviceCode(null);
      apiRequest('POST', 'oauth/device/cancel', userId).then(refreshAccount).catch(function (error) {
        console.warn(error);
      });
    });

    element('simklDisconnect').addEventListener('click', function () {
      var userId = currentUserId();
      window.Dashboard.showLoadingMsg();
      apiRequest('POST', 'logout', userId).then(function () {
        window.Dashboard.hideLoadingMsg();
        refreshAccount();
      }).catch(function (error) {
        window.Dashboard.hideLoadingMsg();
        window.Dashboard.processErrorResponse(error);
      });
    });

    element('simklSettingsForm').addEventListener('submit', function (event) {
      event.preventDefault();
      var userId = normalizeGuid(currentUserId());
      window.Dashboard.showLoadingMsg();
      loadPluginConfig().then(function (config) {
        config.userConfigs = config.userConfigs || [];
        var row = config.userConfigs.filter(function (entry) {
          return normalizeGuid(entry.id) === userId;
        })[0];
        if (!row) {
          row = { id: userId };
          config.userConfigs.push(row);
        }
        row.scrobbleMovies = element('simklScrobbleMovies').checked;
        row.scrobbleShows = element('simklScrobbleShows').checked;
        row.allowRewatch = element('simklAllowRewatch').checked;
        row.minLength = Math.max(0, parseInt(element('simklMinLength').value, 10) || 0);
        row.autoImport = element('simklAutoImport').checked;
        row.autoImportHours = Math.max(1, parseInt(element('simklAutoImportHours').value, 10) || 24);
        return window.ApiClient.updatePluginConfiguration(pluginId, config);
      }).then(function () {
        window.Dashboard.processPluginConfigurationUpdateResult();
      }).catch(function (error) {
        window.Dashboard.hideLoadingMsg();
        window.Dashboard.processErrorResponse(error);
      });
      return false;
    });

    function runImport(button, path, statusLabel) {
      var userId = currentUserId();
      window.Dashboard.showLoadingMsg();
      element('simklImportStatus').textContent = statusLabel;
      apiRequest('POST', path, userId).then(function (result) {
        window.Dashboard.hideLoadingMsg();
        if (result.error) {
          element('simklImportStatus').textContent = result.error;
        } else {
          refreshImportStatus();
        }
      }).catch(function (error) {
        window.Dashboard.hideLoadingMsg();
        window.Dashboard.processErrorResponse(error);
        refreshImportStatus();
      });
      return button;
    }

    element('simklImportChanges').addEventListener('click', function () {
      runImport(this, 'import/check', 'Importing changes…');
    });
    element('simklImportFull').addEventListener('click', function () {
      runImport(this, 'import/run?full=1&reset=0', 'Importing full history…');
    });
    element('simklImportReset').addEventListener('click', function () {
      runImport(this, 'import/reset', 'Resetting and re-importing…');
    });
  })();
  </script>
</div>
"##;

pub fn config_page(plugin_id: &str, plugin_name: &str) -> String {
    PAGE_TEMPLATE
        .replace("__PLUGIN_ID__", plugin_id)
        .replace("__NAME__", plugin_name)
}
