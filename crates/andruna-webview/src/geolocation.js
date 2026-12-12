// navigator.geolocation of a page in an app's WebView (ADR 0117). Runs at
// document creation, before the page's scripts. Permission and positions
// come from the app through the provider's reserved bridge object
// (`__andruna`, method `geolocation`), never from WebView2 asking Windows:
// the app's WebChromeClient decides (onGeolocationPermissionsShowPrompt) and
// the positions are the app's own LocationManager's. `@BRIDGE@` is the
// bridge URL. Only a secure context of the document's own origin asks:
// another origin's frame is refused, as Chromium's default permissions
// policy refuses it.
(function () {
  if (!window.isSecureContext || typeof Geolocation === 'undefined' ||
      typeof GeolocationPosition === 'undefined') return;
  var B = @BRIDGE@;
  var F = window.fetch.bind(window), T = window.setTimeout.bind(window),
      U = window.clearTimeout.bind(window), J = JSON.stringify;
  var G = Geolocation.prototype, PP = GeolocationPosition.prototype,
      CP = GeolocationCoordinates.prototype, EP = GeolocationPositionError.prototype;
  var own;
  try { own = window.top === window || window.top.location.origin === location.origin; }
  catch (x) { own = false; }

  function call(a) {
    return F(B, {method: 'POST', headers: {'Content-Type': 'text/plain'}, body: J(a)})
      .then(function (r) { return r.json(); })
      .then(function (r) { if (r.error) throw new Error(r.error); return r.value; });
  }
  function err(code, message) {
    return Object.create(EP, {code: {value: code, enumerable: true},
                              message: {value: message, enumerable: true}});
  }
  function denied() { return err(1, 'User denied Geolocation'); }
  function unavailable() { return err(2, 'Position unavailable'); }
  function position(v) {
    var c = {latitude: v.latitude, longitude: v.longitude, altitude: v.altitude,
             accuracy: v.accuracy, altitudeAccuracy: v.altitudeAccuracy,
             heading: v.heading, speed: v.speed};
    var d = {};
    Object.keys(c).forEach(function (k) { d[k] = {value: c[k], enumerable: true}; });
    d.toJSON = {value: function () { return c; }};
    var coords = Object.create(CP, d);
    return Object.create(PP, {
      coords: {value: coords, enumerable: true},
      timestamp: {value: v.timestamp, enumerable: true},
      toJSON: {value: function () { return {coords: c, timestamp: v.timestamp}; }}
    });
  }
  // Callbacks run as the browser runs them: an exception in one is the
  // page's uncaught error, not ours.
  function invoke(f, arg) {
    if (typeof f !== 'function') return;
    try { f(arg); } catch (x) { T(function () { throw x; }); }
  }
  function options(o) {
    o = o || {};
    var t = o.timeout === undefined ? Infinity : Math.max(0, Number(o.timeout) || 0);
    return {high: !!o.enableHighAccuracy, age: Math.max(0, Number(o.maximumAge) || 0),
            timeout: t};
  }
  function permit() { return own ? call(['permit']) : Promise.resolve(false); }
  function check(f, name, n) {
    if (typeof f !== 'function') {
      throw new TypeError("Failed to execute '" + name + "' on 'Geolocation': " +
                          "The callback provided as parameter " + n + " is not a function.");
    }
  }

  var watches = {}, next = 1;
  function getCurrentPosition(success, error, opts) {
    check(success, 'getCurrentPosition', 1);
    var o = options(opts);
    permit().then(function (allowed) {
      if (!allowed) { invoke(error, denied()); return; }
      var done = false, timer = null;
      if (o.timeout !== Infinity) {
        timer = T(function () {
          if (!done) { done = true; invoke(error, err(3, 'Timeout expired')); }
        }, o.timeout);
      }
      call(['get', o.high, o.age]).then(function (v) {
        if (done) return;
        done = true;
        U(timer);
        if (v && v.code) invoke(error, err(v.code, v.message));
        else if (v) invoke(success, position(v));
        else invoke(error, unavailable());
      }, function () {
        if (done) return;
        done = true;
        U(timer);
        invoke(error, unavailable());
      });
    }, function () { invoke(error, unavailable()); });
  }
  function watchPosition(success, error, opts) {
    check(success, 'watchPosition', 1);
    var o = options(opts), id = next++, w = {seq: 0, on: true, timer: null};
    watches[id] = w;
    function arm() {
      if (o.timeout === Infinity) return;
      U(w.timer);
      w.timer = T(function () { if (w.on) invoke(error, err(3, 'Timeout expired')); }, o.timeout);
    }
    function poll() {
      if (!w.on) return;
      call(['watch', id, o.high, w.seq]).then(function (v) {
        if (!w.on) return;
        if (v && v.code) { invoke(error, err(v.code, v.message)); T(poll, 5000); return; }
        if (v) { w.seq = v.seq; arm(); invoke(success, position(v)); }
        poll();
      }, function () { if (w.on) T(poll, 5000); });
    }
    permit().then(function (allowed) {
      if (!w.on) return;
      if (!allowed) { w.on = false; delete watches[id]; invoke(error, denied()); return; }
      arm();
      poll();
    }, function () { if (w.on) invoke(error, unavailable()); });
    return id;
  }
  function clearWatch(id) {
    var w = watches[id];
    if (!w) return;
    w.on = false;
    U(w.timer);
    delete watches[id];
    call(['clear', id]).catch(function () {});
  }
  // The methods keep their names and places (Geolocation.prototype).
  [['getCurrentPosition', getCurrentPosition], ['watchPosition', watchPosition],
   ['clearWatch', clearWatch]].forEach(function (m) {
    Object.defineProperty(G, m[0], {value: m[1], writable: true, configurable: true,
                                    enumerable: true});
  });
})();
