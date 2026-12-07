(() => {
    'use strict';

    const pluginId = '40328a87-83cf-41e6-bb91-d06352734703';
    const scriptUrl = document.currentScript.src;
    let activeDialog;

    function api(path, options = {}) {
        const headers = {};
        window.ApiClient.setRequestHeaders(headers);
        return fetch(new URL(path, scriptUrl), {
            ...options,
            headers: { ...headers, 'Content-Type': 'application/json' },
            signal: AbortSignal.timeout(3500)
        });
    }

    async function calibrate(button) {
        if (activeDialog) return;
        const movie = document.querySelector('.htmlvideoplayer video, video.htmlvideoplayer, .videoPlayerContainer video');
        if (!movie) return;

        const id = Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, '0')).join('');
        const dialog = document.createElement('dialog');
        activeDialog = dialog;
        dialog.style.cssText = 'background:#202020;color:#fff;border:1px solid #666;border-radius:8px;width:min(34rem,85vw);padding:1.2rem;box-shadow:0 0 0 100vmax #0009';
        dialog.innerHTML = `
            <h2>Hue Sync · Calibrate light timing</h2>
            <video playsinline loop style="display:block;width:100%;aspect-ratio:16/9;background:#080808"></video>
            <p>Every click marks a color change. If the light changes late, increase the lead. If it changes early, decrease it.</p>
            <p>
                <button class="emby-button raised" type="button" data-step="-25">−25 ms</button>
                <output aria-live="polite" style="display:inline-block;text-align:center;min-width:5rem"></output>
                <button class="emby-button raised" type="button" data-step="25">+25 ms</button>
            </p>
            <p role="status">Loading calibration…</p>
            <button class="emby-button raised button-submit" type="button" data-save disabled>Save lead</button>
            <button class="emby-button raised" type="button" data-close>Close</button>`;
        (document.fullscreenElement ?? document.body).append(dialog);
        dialog.showModal();

        const movieWasPlaying = !movie.paused;
        movie.pause();
        const video = dialog.querySelector('video');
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
                status.textContent = 'Light sync is unavailable for this playback. Check the Hue Sync device settings and reopen calibration.';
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
                const config = await window.ApiClient.getPluginConfiguration(pluginId);
                config.LightLeadMilliseconds = value;
                await window.ApiClient.updatePluginConfiguration(pluginId, config);
                status.textContent = 'Saved lead: ' + value + ' ms';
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
            lead = config.LightLeadMilliseconds ?? 0;
            showLead();
            const data = await response.blob();
            if (!alive) return;
            pending = api('Calibration', {
                method: 'PUT',
                body: JSON.stringify({ id, positionTicks: 0, paused: true, leadMilliseconds: lead })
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
            if (alive) status.textContent = 'Calibration is unavailable. Use an admin account on the device configured for Hue Sync.';
        }
    }

    function addPlayerButton() {
        for (const audio of document.querySelectorAll('button.btnAudio')) {
            if (audio.parentElement.querySelector('.hueSyncPlayerButton')) continue;
            const button = document.createElement('button');
            button.className = 'hueSyncPlayerButton paper-icon-button-light autoSize';
            button.type = 'button';
            button.title = 'Hue Sync light timing';
            button.setAttribute('aria-label', button.title);
            button.innerHTML = '<span class="xlargePaperIconButton material-icons lightbulb" aria-hidden="true"></span>';
            button.onclick = () => { void calibrate(button); };
            audio.after(button);
        }
    }

    new MutationObserver(addPlayerButton).observe(document.body, { childList: true, subtree: true });
    addPlayerButton();
})();
