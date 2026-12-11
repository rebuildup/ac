// ac AtCoder session bridge — content script.
//
// Runs on atcoder.jp only. It relays the one-time
// `ac-login=<port>.<token>.<expiresAtMs>` URL fragment to the extension
// background worker and asks it to attempt delivery, captures the
// persistent `ac-service=<port>.<token>` pairing fragment for the
// daemon's Turnstile bridge (issue #494), and mints Turnstile tokens on
// request by rendering the widget inside this page's own context. It
// never touches cookies itself; HttpOnly `REVEL_SESSION` stays inside
// `chrome.cookies` in the background worker.

'use strict';

function parsePairing(hash) {
    const match = /(?:^|[#&])ac-login=(\d+)\.([0-9a-f]+)(?:\.(\d+))?/i.exec(hash || '');
    if (!match) {
        return null;
    }
    const port = Number.parseInt(match[1], 10);
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
        return null;
    }
    const expiresAt = match[3] === undefined ? NaN : Number.parseInt(match[3], 10);
    return { port, token: match[2].toLowerCase(), expiresAt };
}

function parseServicePairing(hash) {
    const match = /(?:^|[#&])ac-service=(\d+)\.([0-9a-f]+)/i.exec(hash || '');
    if (!match) {
        return null;
    }
    const port = Number.parseInt(match[1], 10);
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
        return null;
    }
    return { port, token: match[2].toLowerCase() };
}

function capturePairing() {
    const hash = window.location.hash;
    const pairing = parsePairing(hash);
    if (pairing) {
        chrome.runtime.sendMessage({
            type: 'ac-login-pairing',
            port: pairing.port,
            token: pairing.token,
            expiresAt: pairing.expiresAt,
        });
    }
    const service = parseServicePairing(hash);
    if (service) {
        chrome.runtime.sendMessage({
            type: 'ac-service-pairing',
            port: service.port,
            token: service.token,
        });
    }
    chrome.runtime.sendMessage({ type: 'ac-login-attempt' });
}

// --- Turnstile mint -------------------------------------------------
//
// The widget must render in the page's own JavaScript world: content
// scripts run in an isolated world and cannot see `window.turnstile`.
// A self-contained page-world script is injected instead; it loads the
// Turnstile API when absent, renders an off-screen widget with the
// sitekey reported by the submit form, and reports the token back via a
// DOM CustomEvent which crosses the world boundary.

const MINT_EVENT = 'ac-turnstile-done';

function mintTurnstile(sitekey, requestId) {
    return new Promise((resolve) => {
        const handler = (event) => {
            const detail = event.detail;
            if (!detail || detail.requestId !== requestId) {
                return;
            }
            document.removeEventListener(MINT_EVENT, handler);
            resolve({ token: detail.token, error: detail.error });
        };
        document.addEventListener(MINT_EVENT, handler);
        const script = document.createElement('script');
        script.textContent = [
            '(function(){',
            'var requestId=' + JSON.stringify(requestId) + ';',
            'var sitekey=' + JSON.stringify(sitekey) + ';',
            'var finished=false;',
            'function done(payload){',
            'if(finished)return;finished=true;',
            'var c=document.getElementById("ac-ts-"+requestId);',
            'if(c)c.remove();',
            'document.dispatchEvent(new CustomEvent("' + MINT_EVENT + '",{detail:Object.assign({requestId:requestId},payload)}));',
            '}',
            'function render(){',
            'if(!document.body){setTimeout(render,50);return;}',
            'var c=document.createElement("div");',
            'c.id="ac-ts-"+requestId;',
            'c.style.cssText="position:fixed;left:-10000px;top:0;width:300px;height:70px;";',
            'document.body.appendChild(c);',
            'try{',
            'window.turnstile.render(c,{sitekey:sitekey,callback:function(t){done({token:t});},"error-callback":function(){done({error:"turnstile challenge error"});}});',
            '}catch(e){done({error:String(e)});}',
            '}',
            'if(window.turnstile){render();return;}',
            'var s=document.createElement("script");',
            's.src="https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit";',
            's.async=true;',
            's.onload=function(){',
            'var tries=0;',
            'var timer=setInterval(function(){',
            'tries+=1;',
            'if(window.turnstile){clearInterval(timer);render();return;}',
            'if(tries>300){clearInterval(timer);done({error:"turnstile api load timeout"});}',
            '},50);',
            '};',
            's.onerror=function(){done({error:"turnstile api failed to load"});};',
            '(document.head||document.documentElement).appendChild(s);',
            'setTimeout(function(){done({error:"turnstile mint timeout"});},30000);',
            '})();',
        ].join('\n');
        (document.documentElement || document.head).appendChild(script);
        script.remove();
        setTimeout(() => {
            document.removeEventListener(MINT_EVENT, handler);
            resolve({ error: 'turnstile mint timeout' });
        }, 35000);
    });
}

chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
    if (message && message.type === 'ac-turnstile-mint') {
        mintTurnstile(message.sitekey, message.request_id)
            .then(sendResponse)
            .catch((error) => sendResponse({ error: String(error) }));
        return true;
    }
    return false;
});

capturePairing();
window.addEventListener('hashchange', capturePairing);
window.addEventListener('load', capturePairing);
