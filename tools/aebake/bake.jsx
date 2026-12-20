// Concat AE template baker - runs inside After Effects (one-time conversion only).
// Reads jobs from D:/ct-tmp/aebake/jobs.tsv (id \t aep \t compName-or-"-" \t outDir \t maxSeconds)
// For each job: opens the project, finds the composition, records the main
// title's style and screen position, disables every text layer, renders a
// transparent ProRes 4444 movie of the decoration and writes <id>.json.
(function(){
  var JOBS = "D:/ct-tmp/aebake/jobs.tsv";
  var LOG  = "D:/ct-tmp/aebake/bake.log";
  function L(s){ var f = File(LOG); f.encoding="UTF-8"; f.open("a"); f.writeln(s); f.close(); }
  function hex2(n){ var s = Math.round(Math.max(0, Math.min(255, n))).toString(16); return s.length < 2 ? "0" + s : s; }
  function jesc(s){
    s = String(s);
    var r = "";
    for (var i=0;i<s.length;i++){
      var c = s.charAt(i), code = s.charCodeAt(i);
      if (c === '"') r += '\\"';
      else if (c === '\\') r += '\\\\';
      else if (code < 32) r += " ";
      else r += c;
    }
    return r;
  }
  function safe(fn, d){ try { return fn(); } catch(e){ return d; } }
  function collectText(comp, depth, out, path, seen){
    if (depth > 3 || seen[comp.id]) return;
    seen[comp.id] = true;
    for (var j=1;j<=comp.numLayers;j++){
      var ly = comp.layer(j);
      var src = safe(function(){ return ly.source; }, null);
      if (ly.matchName === "ADBE Text Layer") {
        out.push({ layer: ly, comp: comp, depth: depth, path: path, seen: seen });
      } else if (src && src instanceof CompItem) {
        collectText(src, depth+1, out, path.concat([{ layer: ly, comp: comp }]), {});
      }
    }
  }
  // Layer-space point of a text layer's rectangle centre, lifted to the main comp.
  function textCentre(entry, t, mainComp){
    var ly = entry.layer, comp = entry.comp;
    var rect = safe(function(){ return ly.sourceRectAtTime(t, false); }, null);
    if (!rect) return null;
    var p = [rect.left + rect.width/2, rect.top + rect.height/2];
    var q = safe(function(){ return ly.toComp(p, t); }, null);
    if (!q) return null;
    var scale = 1;
    var path = entry.path;
    for (var i = path.length - 1; i >= 0; i--){
      var lay = path[i].layer;
      var nq = safe(function(){ return lay.toComp([q[0], q[1]], t); }, null);
      if (nq) q = nq;
      var sc = safe(function(){ return lay.property("ADBE Transform Group").property("ADBE Scale").value[0]; }, 100);
      scale *= (sc / 100);
    }
    return { x: q[0], y: q[1], w: rect.width, h: rect.height, scale: scale };
  }
  app.beginSuppressDialogs();
  var jobsFile = File(JOBS);
  if (!jobsFile.exists){ L("no jobs file"); app.quit(); return; }
  jobsFile.encoding = "UTF-8"; jobsFile.open("r"); var text = jobsFile.read(); jobsFile.close();
  var lines = text.split("\n");
  for (var li = 0; li < lines.length; li++){
    var raw = lines[li].replace(/\r/g, "");
    if (!raw || raw.charAt(0) === "#") continue;
    var parts = raw.split("\t");
    if (parts.length < 5) continue;
    var id = parts[0], aep = parts[1], compName = parts[2], outDir = parts[3], maxSeconds = parseFloat(parts[4]);
    L("JOB " + id + " | " + aep);
    try {
      var f = File(aep);
      if (!f.exists) { L("  missing aep"); continue; }
      app.open(f);
      var target = null;
      for (var i=1;i<=app.project.numItems;i++){
        var it = app.project.item(i);
        if (it instanceof CompItem && it.name === compName) target = it;
      }
      if (!target) { L("  comp not found: " + compName); try{ app.project.close(CloseOptions.DO_NOT_SAVE_CHANGES); }catch(e0){} continue; }
      var tmid = Math.min(target.duration * 0.4, 2.0);
      // ---- collect text layers (main comp + precomps) ----
      var entries = [];
      collectText(target, 0, entries, [], {});
      var mainTexts = [];
      var allTexts = [];
      for (var e=0;e<entries.length;e++){
        var en = entries[e];
        var tp = safe(function(){ return en.layer.property("ADBE Text Properties"); }, null);
        if (!tp) continue;
        var td = safe(function(){ return tp.property("ADBE Text Document").value; }, null);
        if (!td) continue;
        var c = textCentre(en, Math.min(tmid, en.comp.duration * 0.4), target);
        var item = { entry: en, td: td, centre: c, enabled: en.layer.enabled };
        allTexts.push(item);
        if (en.depth === 0) mainTexts.push(item);
      }
      // primary = enabled main-comp text with largest font size; fall back to any
      function biggest(list){
        var best = null;
        for (var i=0;i<list.length;i++){ if (!list[i].enabled) continue; if (!best || list[i].td.fontSize > best.td.fontSize) best = list[i]; }
        return best;
      }
      var primary = biggest(mainTexts) || biggest(allTexts) || allTexts[0] || null;
      var meta = { id: id, comp: target.name, width: target.width, height: target.height, fps: target.frameRate, duration: target.duration, textCount: allTexts.length, mainTextCount: mainTexts.length, style: null };
      if (primary){
        var td = primary.td;
        var cx = primary.centre ? primary.centre.x / target.width : 0.5;
        var cy = primary.centre ? primary.centre.y / target.height : 0.5;
        var sizePx = td.fontSize * (primary.centre ? primary.centre.scale : 1);
        if (!(sizePx > 0)) sizePx = td.fontSize;
        var col = safe(function(){ return td.fillColor; }, [1,1,1]);
        meta.style = {
          text: td.text,
          font: td.font,
          sizePx: sizePx,
          sizeFrac: sizePx / target.height,
          color: "#" + hex2(col[0]*255) + hex2(col[1]*255) + hex2(col[2]*255),
          centerX: cx,
          centerY: cy,
          tracking: safe(function(){ return td.tracking; }, 0)
        };
      }
      // ---- disable every text layer so only the decoration renders ----
      var disabled = 0;
      for (var e=0;e<entries.length;e++){
        var ly2 = entries[e].layer;
        try { if (ly2.enabled) { ly2.enabled = false; disabled++; } } catch(e3){}
      }
      meta.disabledTextLayers = disabled;
      // ---- render ----
      var dur = target.duration;
      if (maxSeconds > 0 && dur > maxSeconds) dur = maxSeconds;
      var rq = app.project.renderQueue.items.add(target);
      rq.timeSpanStart = 0;
      rq.timeSpanDuration = dur;
      rq.render = true;
      var outFolder = Folder(outDir); if (!outFolder.exists) outFolder.create();
      var rawFile = outDir + "/" + id + "_raw.mov";
      var om = rq.outputModule(1);
      om.file = File(rawFile);
      meta.seconds = dur;
      L("  rendering " + target.width + "x" + target.height + " dur=" + dur + " textLayers=" + allTexts.length + " disabled=" + disabled);
      var t0 = new Date().getTime();
      app.project.renderQueue.render();
      var t1 = new Date().getTime();
      meta.renderSeconds = Math.round((t1 - t0) / 1000);
      L("  rendered in " + meta.renderSeconds + "s");
      // ---- write metadata ----
      var json = "{";
      json += "\"id\":\"" + jesc(meta.id) + "\",";
      json += "\"comp\":\"" + jesc(meta.comp) + "\",";
      json += "\"width\":" + meta.width + ",\"height\":" + meta.height + ",";
      json += "\"fps\":" + meta.fps + ",\"duration\":" + meta.duration + ",";
      json += "\"seconds\":" + meta.seconds + ",";
      json += "\"textCount\":" + meta.textCount + ",\"mainTextCount\":" + meta.mainTextCount + ",";
      json += "\"disabledTextLayers\":" + meta.disabledTextLayers + ",";
      json += "\"renderSeconds\":" + meta.renderSeconds + ",";
      if (meta.style){
        var st = meta.style;
        json += "\"style\":{\"text\":\"" + jesc(st.text) + "\",\"font\":\"" + jesc(st.font) + "\",\"sizePx\":" + st.sizePx + ",\"sizeFrac\":" + st.sizeFrac + ",\"color\":\"" + st.color + "\",\"centerX\":" + st.centerX + ",\"centerY\":" + st.centerY + ",\"tracking\":" + st.tracking + "}";
      } else json += "\"style\":null";
      json += "}";
      var mf = File(outDir + "/" + id + ".json"); mf.encoding = "UTF-8"; mf.open("w"); mf.write(json); mf.close();
    } catch(err){ L("  ERROR " + err + " @" + err.line); }
    try { app.project.close(CloseOptions.DO_NOT_SAVE_CHANGES); } catch(e9){}
  }
  L("DONE");
  app.quit();
})();