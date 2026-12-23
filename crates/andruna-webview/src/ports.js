// WebMessage and WebMessagePort in a page of an app's WebView (ADR 0117).
// Runs once per message with ports or data of the app, in the main frame's
// document, through the DevTools protocol. Only a document of the target
// origin takes the message: `location` cannot be replaced by the page. The
// page gets real MessagePorts; the other end of each stays here and passes
// messages to and from the host. The result is the function the host calls
// for these ports from then on, by its DevTools object: it ends with the
// document, so nothing reaches the document that replaces this one.
// Data travels as the JSON text of a string, which keeps every UTF-16 unit.
// `target` is an origin or '*', `names` are the host's unguessable names of
// the ports, `binding` is the host's DevTools binding.
(function (target, data, names, binding) {
  if (target !== '*' && location.origin !== target) return null;
  var send = window[binding], stringify = JSON.stringify, parse = JSON.parse, count = 0;
  var ports = {__proto__: null};
  function hold(name, port) {
    ports[name] = port;
    port.onmessage = function (e) {
      // A port the page sends gets a name made from its carrier's.
      var held = Array.prototype.map.call(e.ports, function (p) {
        return [name + '.' + (++count), p];
      });
      send(stringify({
        port: name,
        data: typeof e.data === 'string' ? stringify(e.data) : null,
        ports: held.map(function (h) { return h[0]; })
      }));
      held.forEach(function (h) { hold(h[0], h[1]); });
    };
  }
  function open(names) {
    return names.map(function (name) {
      var c = new MessageChannel();
      hold(name, c.port1);
      return c.port2;
    });
  }
  window.dispatchEvent(new MessageEvent('message',
      {data: parse(data), origin: '', ports: open(names)}));
  return names.length === 0 ? null : function (op, name, data, names) {
    var p = ports[name];
    if (!p) return;
    if (op === 'close') {
      delete ports[name];
      p.close();
    } else {
      p.postMessage(parse(data), open(names));
    }
  };
})
