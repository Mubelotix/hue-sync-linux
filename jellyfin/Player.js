(() => {
    'use strict';

    const pluginName = 'HomeAssistant Lights';
    const pluginId = '40328a87-83cf-41e6-bb91-d06352734703';
    const scriptUrl = document.currentScript.src;
    let activeDialog;
    let activeMenu;
    let analysisIndicator;

    const styles = document.createElement('style');
    styles.textContent = `
        .hueSyncMenu {
            position: fixed;
            inset: auto;
            margin: 0;
            padding: 0;
            border: 0;
            border-radius: .4em;
            width: min(19rem, calc(100vw - 24px));
            overflow-y: auto;
            background: var(--jf-palette-background-default, #101010);
            color: var(--jf-palette-text-primary, #fff);
            box-shadow: 0 .4rem 1.25rem #0008;
        }
        .hueSyncMenu [hidden] { display: none !important; }
        .hueSyncMenu .actionSheetTitle { font-size: 1.25em; }
        .hueSyncMenu .hueSyncSectionTitle {
            display: block;
            padding: .5em .75rem;
            font-size: .85em;
            color: var(--jf-palette-text-secondary, #bbb);
        }
        .hueSyncMenu [aria-pressed="false"] .check { visibility: hidden; }
        .hueSyncMenu [role="status"]:empty, .hueSyncMenu [data-analysis]:empty { display: none; }
        .videoOsdBottom.hueSyncMenuOpen { display: flex !important; opacity: 1; }
        .hueSyncPlayerButton { position: relative; overflow: visible; }
        .hueSyncProgress {
            position: absolute;
            top: calc(100% - .15em);
            left: 50%;
            transform: translateX(-50%);
            padding: 0 .25em;
            border-radius: .25em;
            background: #101010;
            color: #fff;
            font-size: .75rem;
            white-space: nowrap;
            pointer-events: none;
        }
    `;
    document.head.append(styles);

    function api(path, options = {}) {
        const headers = {};
        window.ApiClient.setRequestHeaders(headers);
        return fetch(new URL(path, scriptUrl), {
            ...options,
            headers: { ...headers, 'Content-Type': 'application/json' },
            signal: AbortSignal.timeout(3500)
        });
    }

    function playerVideo() {
        return document.querySelector('.videoPlayerContainer-onTop video.htmlvideoplayer')
            ?? document.querySelector('.htmlvideoplayer video, video.htmlvideoplayer, .videoPlayerContainer video');
    }

    function isAnalyzing(state) {
        return state?.analyzing && state.enabled && state.selectedBulbs.length > 0;
    }

    function paintAnalysis(button, state) {
        const badge = button.querySelector('.hueSyncProgress');
        const analyzing = isAnalyzing(state);
        const queued = analyzing && Number.isInteger(state.analysisQueuePosition);
        const percent = analyzing && Number.isInteger(state.analysisPercent) ? state.analysisPercent + '%' : null;
        badge.hidden = !analyzing;
        const text = analyzing ? (queued ? 'Queued' : percent ?? '…') : '';
        if (badge.textContent !== text) badge.textContent = text;
        const description = queued ? ', video analysis queued' : analyzing ? ', analyzing ' + (percent ?? 'video') : '';
        button.setAttribute('aria-label', pluginName + description);
    }

    function watchAnalysis(movie) {
        const listeners = new AbortController();
        let timer;
        let generation = 0;
        let currentState;
        let startupChecks = 0;

        function show(state) {
            currentState = state;
            for (const button of document.querySelectorAll('.hueSyncPlayerButton')) paintAnalysis(button, state);
            if (activeMenu?.movie === movie) activeMenu.showAnalysis(state);
        }

        function stop() {
            generation++;
            clearTimeout(timer);
            startupChecks = 0;
            show(null);
        }

        function refresh(state) {
            const run = ++generation;
            clearTimeout(timer);
            let retries = 4;
            // A successful initial response can still describe the previous video until Jellyfin reports the new playback.
            if (!state) startupChecks = 4;
            async function poll() {
                try {
                    const response = await api('PlaybackLights', { cache: 'no-store' });
                    if (!response.ok) throw new Error('Playback not available');
                    const current = await response.json();
                    if (run !== generation) return;
                    retries = 4;
                    show(current);
                    if (isAnalyzing(current)) {
                        startupChecks = 0;
                        timer = setTimeout(poll, 1500);
                    } else if (startupChecks-- > 0) {
                        timer = setTimeout(poll, 1500);
                    }
                } catch {
                    if (run !== generation) return;
                    // The Web player can start before Jellyfin delivers the playback event.
                    if (retries-- > 0) timer = setTimeout(poll, 1500);
                    else show(null);
                }
            }

            if (!state) void poll();
            else {
                show(state);
                if (isAnalyzing(state) || startupChecks > 0) timer = setTimeout(poll, 1500);
            }
        }

        const options = { signal: listeners.signal };
        movie.addEventListener('playing', () => refresh(), options);
        movie.addEventListener('loadedmetadata', () => refresh(), options);
        movie.addEventListener('emptied', () => { stop(); refresh(); }, options);
        movie.addEventListener('ended', stop, options);
        refresh();
        return { movie, refresh, paint(button) { paintAnalysis(button, currentState); }, dispose() { stop(); listeners.abort(); } };
    }

    function trackAnalysis(movie) {
        if (analysisIndicator?.movie === movie) return;
        analysisIndicator?.dispose();
        analysisIndicator = movie ? watchAnalysis(movie) : undefined;
    }

    function openDialog(content) {
        const dialog = document.createElement('dialog');
        activeDialog = dialog;
        dialog.style.cssText = 'background:#202020;color:#fff;border:1px solid #666;border-radius:8px;width:min(34rem,85vw);padding:1.2rem;box-shadow:0 0 0 100vmax #0009';
        dialog.innerHTML = content;
        (document.fullscreenElement ?? document.body).append(dialog);
        dialog.showModal();
        return dialog;
    }

    function menuRow(label, icon, hasAside = false) {
        const row = document.createElement('button');
        row.type = 'button';
        row.className = 'emby-button listItem listItem-button actionSheetMenuItem';
        row.innerHTML = `
            <span class="actionsheetMenuItemIcon listItemIcon listItemIcon-transparent material-icons" aria-hidden="true"></span>
            <span class="listItemBody actionsheetListItemBody">
                <span class="listItemBodyText actionSheetItemText"></span>
            </span>`;
        row.querySelector('.material-icons').classList.add(icon);
        row.querySelector('.actionSheetItemText').textContent = label;
        if (hasAside) {
            const aside = document.createElement('span');
            aside.className = 'listItemAside actionSheetItemAsideText';
            row.append(aside);
        }
        return row;
    }

    async function openMenu(button) {
        if (activeDialog) return;
        if (activeMenu) {
            const sameButton = activeMenu.button === button;
            activeMenu.close();
            if (sameButton) return;
        }
        const movie = playerVideo();
        if (!movie) return;
        trackAnalysis(movie);

        const menu = document.createElement('div');
        menu.className = 'dialog actionSheet actionsheet-not-fullscreen hueSyncMenu';
        menu.setAttribute('popover', 'auto');
        menu.setAttribute('role', 'dialog');
        menu.setAttribute('aria-labelledby', 'hueSyncMenuTitle');
        menu.tabIndex = -1;
        menu.innerHTML = `
            <div class="actionSheetContent">
                <h2 class="actionSheetTitle" id="hueSyncMenuTitle">${pluginName}</h2>
                <p class="actionSheetText" role="status">Loading lights…</p>
                <p class="actionSheetText secondary" data-analysis></p>
                <div class="actionSheetScroller" data-controls hidden>
                    <div data-bulbs role="group" aria-label="Bulbs for this playback">
                        <div class="actionsheetDivider" aria-hidden="true"></div>
                        <span class="hueSyncSectionTitle">Bulbs for this playback</span>
                    </div>
                </div>
                <div class="actionSheetScroller" data-calibration-bulbs hidden></div>
            </div>`;

        const controls = menu.querySelector('[data-controls]');
        const calibrationBulbs = menu.querySelector('[data-calibration-bulbs]');
        const bulbs = menu.querySelector('[data-bulbs]');
        const status = menu.querySelector('[role=status]');
        const analysisStatus = menu.querySelector('[data-analysis]');
        const enabled = menuRow('Light sync', 'lightbulb', true);
        const calibration = menuRow('Calibrate light timing', 'tune');
        calibration.hidden = true;
        controls.prepend(enabled);
        controls.append(calibration);
        const bulbRows = new Map();
        const toolbar = button.closest('.videoOsdBottom');
        const listeners = new AbortController();
        let state;

        function position() {
            const anchor = button.getBoundingClientRect();
            const right = Math.min(innerWidth - anchor.right, innerWidth - menu.offsetWidth - 12);
            menu.style.right = Math.max(12, right) + 'px';
            menu.style.bottom = Math.max(12, innerHeight - anchor.top + 8) + 'px';
            menu.style.maxHeight = Math.max(80, anchor.top - 20) + 'px';
        }

        function close() {
            if (activeMenu?.menu !== menu) return;
            activeMenu = undefined;
            listeners.abort();
            toolbar?.classList.remove('hueSyncMenuOpen');
            button.setAttribute('aria-expanded', 'false');
            menu.remove();
        }

        function render() {
            enabled.setAttribute('aria-pressed', String(state.enabled));
            enabled.querySelector('.listItemAside').textContent = state.enabled ? 'On' : 'Off';
            const selected = new Set(state.selectedBulbs);
            for (const [entity, row] of bulbRows) row.setAttribute('aria-pressed', String(selected.has(entity)));
            calibration.disabled = !state.enabled || selected.size === 0;
            showAnalysis(state);
            if (analysisIndicator?.movie === movie) analysisIndicator.refresh(state);
        }

        function showAnalysis(current) {
            let message = '';
            if (isAnalyzing(current)) {
                if (Number.isInteger(current.analysisQueuePosition)) {
                    message = 'Video analysis queued (position ' + current.analysisQueuePosition + ')';
                } else if (Number.isInteger(current.analysisPercent)) {
                    message = 'Analyzing video: ' + current.analysisPercent + '%';
                } else {
                    message = 'Waiting for video analysis…';
                }
            }
            if (analysisStatus.textContent !== message) analysisStatus.textContent = message;
        }

        async function update(row, syncEnabled, selection) {
            const rows = [enabled, ...bulbRows.values(), calibration];
            for (const control of rows) control.disabled = true;
            status.textContent = 'Applying…';
            try {
                const response = await api('PlaybackLights', {
                    method: 'PUT',
                    body: JSON.stringify({
                        playbackId: state.playbackId,
                        enabled: syncEnabled,
                        selectedBulbs: selection
                    })
                });
                if (!response.ok) throw new Error('Playback lights unavailable');
                state = await response.json();
                status.textContent = '';
            } catch {
                status.textContent = 'Could not change the lights. If playback changed, reopen this menu.';
            } finally {
                for (const control of rows) control.disabled = false;
                render();
                if (menu.matches(':popover-open')) row.focus();
            }
        }

        activeMenu = { menu, button, movie, close, showAnalysis };
        menu.addEventListener('toggle', event => { if (event.newState === 'closed') close(); });
        menu.addEventListener('keydown', event => {
            if (event.key !== 'Escape') return;
            event.preventDefault();
            event.stopPropagation();
            close();
            button.focus();
        });
        movie.addEventListener('ended', close, { signal: listeners.signal });
        window.addEventListener('resize', position, { signal: listeners.signal });
        toolbar?.classList.add('hueSyncMenuOpen');
        button.setAttribute('aria-expanded', 'true');
        (document.fullscreenElement ?? document.body).append(menu);
        menu.showPopover({ source: button });
        position();
        menu.focus();

        enabled.onclick = () => { void update(enabled, !state.enabled, state.selectedBulbs); };
        function startCalibration(entity) {
            close();
            void calibrate(button, entity);
        }

        calibration.onclick = () => {
            const selected = state.selectedBulbs;
            if (selected.length === 1) {
                startCalibration(selected[0]);
                return;
            }

            const title = menu.querySelector('.actionSheetTitle');
            const back = menuRow('Back', 'arrow_back');
            back.onclick = () => {
                title.textContent = pluginName;
                calibrationBulbs.hidden = true;
                controls.hidden = false;
                calibration.focus();
            };
            calibrationBulbs.replaceChildren(back);
            for (const entity of selected) {
                const row = menuRow(entity, 'lightbulb');
                row.onclick = () => startCalibration(entity);
                calibrationBulbs.append(row);
            }
            title.textContent = 'Choose a bulb to calibrate';
            controls.hidden = true;
            calibrationBulbs.hidden = false;
            back.focus();
        };

        try {
            // Only administrators can save a calibration to the server's defaults.
            void window.ApiClient.getCurrentUser().then(user => {
                calibration.hidden = !user.Policy?.IsAdministrator;
            }).catch(() => {});
            const response = await api('PlaybackLights', { cache: 'no-store' });
            if (!response.ok) throw new Error('Playback lights unavailable');
            state = await response.json();
            for (const entity of state.availableBulbs) {
                const row = menuRow(entity, 'check');
                row.onclick = () => {
                    const selected = new Set(state.selectedBulbs);
                    if (!selected.delete(entity)) selected.add(entity);
                    void update(row, state.enabled, [...selected]);
                };
                bulbs.append(row);
                bulbRows.set(entity, row);
            }
            render();
            controls.hidden = false;
            status.textContent = '';
        } catch {
            status.textContent = pluginName + ' is unavailable for this playback. Check that lighting sync is enabled and Light entities contains at least one ID, such as light.living_room. Jellyfin device ID is optional.';
        }
    }

    async function calibrate(button, entity) {
        if (activeDialog) return;
        const movie = playerVideo();
        if (!movie) return;

        const id = Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, '0')).join('');
        const dialog = openDialog(`
            <h2>${pluginName} · Calibrate light timing</h2>
            <p data-target></p>
            <video playsinline loop style="display:block;width:100%;aspect-ratio:16/9;background:#080808"></video>
            <p>Every click marks a color change. If the light changes late, increase the lead. If it changes early, decrease it.</p>
            <p>
                <button class="emby-button raised" type="button" data-step="-25">−25 ms</button>
                <output aria-live="polite" style="display:inline-block;text-align:center;min-width:5rem"></output>
                <button class="emby-button raised" type="button" data-step="25">+25 ms</button>
            </p>
            <p role="status">Loading calibration…</p>
            <button class="emby-button raised button-submit" type="button" data-save disabled>Save lead</button>
            <button class="emby-button raised" type="button" data-close>Close</button>`);

        const movieWasPlaying = !movie.paused;
        movie.pause();
        const video = dialog.querySelector('video');
        dialog.querySelector('[data-target]').textContent = 'Testing ' + entity;
        const output = dialog.querySelector('output');
        const status = dialog.querySelector('[role=status]');
        const save = dialog.querySelector('[data-save]');
        const adjust = Array.from(dialog.querySelectorAll('[data-step]'));
        for (const control of adjust) control.disabled = true;
        let lead = 0;
        let objectUrl;
        let alive = true;
        let timer;
        let entered = false;
        let pending;
        let waiting = true;

        function showLead() {
            output.value = String(lead) + ' ms';
        }

        function report() {
            if (!alive || !entered || pending) return;
            pending = api('Calibration', {
                method: 'PUT',
                body: JSON.stringify({
                    id,
                    entityId: entity,
                    positionTicks: Math.min(780000000, Math.round(video.currentTime * 10000000)),
                    paused: waiting || video.paused || video.seeking || video.ended,
                    leadMilliseconds: lead
                })
            }).then(response => {
                if (!response.ok) throw new Error('Calibration report failed');
            }).catch(() => {
                if (!alive) return;
                video.pause();
                clearInterval(timer);
                save.disabled = true;
                for (const control of adjust) control.disabled = true;
                status.textContent = 'Light sync is unavailable for this playback. Check the device settings and reopen calibration.';
            }).finally(() => { pending = undefined; });
        }

        async function close() {
            if (!alive) return;
            alive = false;
            clearInterval(timer);
            video.pause();
            if (objectUrl) URL.revokeObjectURL(objectUrl);
            dialog.close();
            dialog.remove();
            await pending;
            if (entered) await api('Calibration?id=' + id, { method: 'DELETE', keepalive: true }).catch(() => {});
            activeDialog = undefined;
            if (movieWasPlaying && movie.isConnected && button.isConnected) await movie.play().catch(() => {});
        }

        dialog.querySelector('[data-close]').onclick = close;
        dialog.addEventListener('cancel', event => { event.preventDefault(); void close(); });
        for (const control of adjust) {
            control.onclick = () => {
                lead = Math.max(-5000, Math.min(5000, lead + Number(control.dataset.step)));
                showLead();
                status.textContent = 'Previewing this lead. Save to use it for regular playback.';
                report();
            };
        }
        save.onclick = async () => {
            save.disabled = true;
            const value = lead;
            try {
                const response = await api('CalibrationLead', {
                    method: 'PUT', body: JSON.stringify({ id, leadMilliseconds: value })
                });
                if (!response.ok) throw new Error('Calibration save failed');
                status.textContent = 'Saved ' + entity + ': ' + value + ' ms';
            } catch {
                status.textContent = 'Could not save the lead.';
            } finally {
                save.disabled = false;
            }
        };

        video.addEventListener('playing', () => { waiting = false; report(); });
        video.addEventListener('waiting', () => { waiting = true; report(); });
        for (const event of ['pause', 'seeking', 'seeked', 'ended']) video.addEventListener(event, report);

        try {
            const [config, response] = await Promise.all([
                window.ApiClient.getPluginConfiguration(pluginId), api('CalibrationClip')
            ]);
            if (!alive) return;
            if (!response.ok) throw new Error('Calibration video unavailable');
            lead = config.LightTimings?.find(timing => timing.EntityId === entity)?.LeadMilliseconds
                ?? config.LightLeadMilliseconds ?? 0;
            showLead();
            const data = await response.blob();
            if (!alive) return;
            pending = api('Calibration', {
                method: 'PUT',
                body: JSON.stringify({ id, entityId: entity, positionTicks: 0, paused: true, leadMilliseconds: lead })
            }).then(result => { entered = result.ok; }).catch(() => {}).finally(() => { pending = undefined; });
            await pending;
            if (!alive) return;
            if (!entered) throw new Error('Calibration unavailable');
            objectUrl = URL.createObjectURL(data);
            video.src = objectUrl;
            video.volume = movie.volume;
            video.controls = true;
            status.textContent = 'Previewing the saved lead.';
            save.disabled = false;
            for (const control of adjust) control.disabled = false;
            timer = setInterval(() => {
                if (button.isConnected && movie.isConnected) report();
                else void close();
            }, 750);
            await video.play().catch(() => {
                if (alive) status.textContent = 'Press Play on the test video to start.';
            });
        } catch {
            if (alive) status.textContent = 'Calibration is unavailable. Use an admin account on the device configured for ' + pluginName + '.';
        }
    }

    function addPlayerButton() {
        if (activeMenu && (!activeMenu.movie.isConnected || !activeMenu.button.isConnected)) activeMenu.close();
        for (const audio of document.querySelectorAll('button.btnAudio')) {
            if (audio.parentElement.querySelector('.hueSyncPlayerButton')) continue;
            const button = document.createElement('button');
            button.className = 'hueSyncPlayerButton paper-icon-button-light autoSize';
            button.type = 'button';
            button.title = pluginName;
            button.setAttribute('aria-label', button.title);
            button.setAttribute('aria-haspopup', 'dialog');
            button.setAttribute('aria-expanded', 'false');
            button.innerHTML = '<span class="xlargePaperIconButton material-icons lightbulb" aria-hidden="true"></span>'
                + '<span class="hueSyncProgress" aria-hidden="true" hidden></span>';
            button.onclick = () => { void openMenu(button); };
            audio.after(button);
            analysisIndicator?.paint(button);
        }
        trackAnalysis(playerVideo());
    }

    new MutationObserver(addPlayerButton).observe(document.body, { childList: true, subtree: true });
    addPlayerButton();
})();
