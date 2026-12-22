// Draws the two history charts on the "Geschiedenis" page with Apache ECharts.
// The numbers come from /geschiedenis/data as JSON.
//
// Temperature and humidity get their own chart (one scale each), placed under
// each other with the same time axis. Zooming in one zooms the other too.
(function () {
  "use strict";

  var holder = document.getElementById("grafiek-data");
  var tempEl = document.getElementById("grafiek-temp");
  var rhEl = document.getElementById("grafiek-rh");
  if (!holder || !tempEl || !rhEl || !window.echarts) return;

  var MIN_ZOOM_MS = 3 * 60 * 60 * 1000;

  // Dutch number format: 18,4
  function nl(v, digits) {
    if (v === null || v === undefined) return "–";
    return v.toLocaleString("nl-NL", {
      minimumFractionDigits: digits,
      maximumFractionDigits: digits,
    });
  }
  function when(ms) {
    return new Date(ms).toLocaleString("nl-NL", {
      timeZone: "Europe/Amsterdam",
      day: "2-digit", month: "2-digit", year: "numeric",
      hour: "2-digit", minute: "2-digit",
    });
  }

  // Colours come from the stylesheet, so light and dark mode both work.
  function colours() {
    var css = getComputedStyle(document.body);
    var get = function (name) { return css.getPropertyValue(name).trim(); };
    var probe = function (name) {
      // light-dark() values must be resolved by the browser: let it paint one.
      var el = document.createElement("span");
      el.style.color = "var(" + name + ")";
      document.body.appendChild(el);
      var c = getComputedStyle(el).color;
      el.remove();
      return c || get(name);
    };
    return {
      ink: probe("--ink"), soft: probe("--soft"), line: probe("--line"),
      card: probe("--card"), s1: probe("--series-1"), s2: probe("--series-2"),
      outside: probe("--outside"),
      bad: probe("--bad"), letop: probe("--letop"),
    };
  }

  function limitLine(value, label, colour) {
    return {
      yAxis: value,
      lineStyle: { color: colour, type: "dashed", width: 1 },
      label: { formatter: label, position: "insideStartTop", color: colour, fontSize: 12 },
    };
  }

  function base(c, unit, showSlider) {
    return {
      animation: false,
      textStyle: { fontFamily: "system-ui, -apple-system, Segoe UI, Roboto, sans-serif" },
      grid: { left: 8, right: 16, top: 36, bottom: showSlider ? 64 : 24, containLabel: true },
      tooltip: {
        trigger: "axis",
        backgroundColor: c.card, borderColor: c.line, textStyle: { color: c.ink },
        axisPointer: { type: "line", lineStyle: { color: c.soft } },
        formatter: function (items) {
          var out = when(items[0].value[0]);
          items.forEach(function (it) {
            if (it.value[1] === null) return;
            out += "<br>" + it.marker + it.seriesName + ": <b>" +
              nl(it.value[1], unit === "%" ? 0 : 1) + " " + unit + "</b>";
          });
          return out;
        },
      },
      xAxis: {
        type: "time",
        axisLine: { lineStyle: { color: c.line } },
        axisLabel: { color: c.soft, hideOverlap: true },
        splitLine: { show: false },
      },
      yAxis: {
        type: "value", scale: true,
        minInterval: 1, // labels are whole numbers, so never show one twice
        axisLabel: { color: c.soft, formatter: function (v) { return nl(v, 0) + " " + unit; } },
        splitLine: { lineStyle: { color: c.line, opacity: 0.6 } },
      },
      // Both charts need the same zoom controls in the same order: connected
      // charts match them by position. A chart without a visible slider still
      // has a hidden one, otherwise it ignores the slider of the other chart.
      // "filter" makes the vertical scale fit the values of the zoomed period.
      // It drops readings outside that period, so keep at least 3 hours in view:
      // zooming in between two readings would leave an empty chart.
      dataZoom: [
        { type: "inside", filterMode: "filter", minValueSpan: MIN_ZOOM_MS },
        { type: "slider", show: showSlider, height: 28, bottom: 12, filterMode: "filter", minValueSpan: MIN_ZOOM_MS,
          borderColor: c.line, textStyle: { color: c.soft },
          labelFormatter: function (ms) { return when(ms); } },
      ],
    };
  }

  function draw(data) {
    var c = colours();
    // On a narrow phone screen the names at the line ends take too much room;
    // the legend above the chart names the lines instead.
    var narrow = tempEl.clientWidth < 560;
    var pairs = function (values) {
      return data.t.map(function (t, i) { return [t, values[i]]; });
    };
    var out = data.outside || { t: [], temp: [], rh: [] };
    var hasOutside = out.t.length > 0;
    // No sensor readings in this period: draw only the outside weather.
    var hasInside = data.t.length > 0;
    var outPairs = function (values) {
      return out.t.map(function (t, i) { return [t, values[i]]; });
    };
    var lineSeries = function (name, values, colour, extra) {
      var s = {
        name: name, type: "line", data: values, showSymbol: false,
        connectNulls: false, lineStyle: { width: 2, color: colour },
        itemStyle: { color: colour }, emphasis: { disabled: true },
        // Name at the end of the line, so colour is never the only clue.
        endLabel: { show: !narrow, formatter: name, color: c.ink, fontSize: 12 },
      };
      for (var k in extra) s[k] = extra[k];
      return s;
    };

    var tOpt = base(c, "°C", false);
    tOpt.xAxis.min = data.from; tOpt.xAxis.max = data.to;
    tOpt.grid.right = narrow ? 16 : 96;
    tOpt.legend = { top: 0, left: 8, textStyle: { color: c.ink }, itemWidth: 18 };
    tOpt.series = !hasInside ? [] : [
      lineSeries(hasOutside ? "Binnen" : "Temperatuur", pairs(data.temp), c.s1, {
        markLine: {
          symbol: "none", silent: true,
          data: [
            limitLine(data.limits.temp_min, "Vorstgrens " + nl(data.limits.temp_min, 0) + " °C", c.bad),
            limitLine(data.limits.temp_max, "Te warm " + nl(data.limits.temp_max, 0) + " °C", c.bad),
          ],
        },
      }),
      lineSeries("Dauwpunt", pairs(data.dew), c.s2, { lineStyle: { width: 2, color: c.s2, type: [6, 4] } }),
    ];
    // Outside weather: a thin grey line behind the inside values.
    if (hasOutside) {
      tOpt.series.unshift(lineSeries("Buiten", outPairs(out.temp), c.outside,
        { lineStyle: { width: 1.5, color: c.outside }, z: 1 }));
    }

    var hOpt = base(c, "%", true);
    hOpt.xAxis.min = data.from; hOpt.xAxis.max = data.to;
    hOpt.grid.right = narrow ? 16 : 96;
    hOpt.series = !hasInside ? [] : [
      lineSeries("Binnen", pairs(data.rh), c.s1, {
        endLabel: { show: !narrow && hasOutside, formatter: "Binnen", color: c.ink, fontSize: 12 },
        markLine: {
          symbol: "none", silent: true,
          data: [limitLine(data.limits.rh_high, "Te vochtig " + nl(data.limits.rh_high, 0) + " %", c.bad)],
        },
      }),
    ];
    if (hasOutside) {
      hOpt.series.unshift(lineSeries("Buiten", outPairs(out.rh), c.outside,
        { lineStyle: { width: 1.5, color: c.outside }, z: 1 }));
      hOpt.legend = { top: 0, left: 8, textStyle: { color: c.ink }, itemWidth: 18 };
    }

    var tChart = echarts.init(tempEl, null, { locale: "NL", renderer: "canvas" });
    var hChart = echarts.init(rhEl, null, { locale: "NL", renderer: "canvas" });
    tChart.setOption(tOpt);
    hChart.setOption(hOpt);
    // Zooming or pointing in one chart does the same in the other.
    echarts.connect([tChart, hChart]);
    window.addEventListener("resize", function () { tChart.resize(); hChart.resize(); });
    return [tChart, hChart];
  }

  fetch(holder.dataset.url, { credentials: "same-origin" })
    .then(function (r) { return r.json(); })
    .then(function (data) {
      var charts = draw(data);
      // Redraw with the other colours when the phone switches light/dark mode.
      var dark = window.matchMedia("(prefers-color-scheme: dark)");
      if (dark.addEventListener) dark.addEventListener("change", function () {
        charts.forEach(function (ch) { ch.dispose(); });
        charts = draw(data);
      });
    })
    .catch(function () {
      tempEl.textContent = "De grafiek kon niet worden geladen. Probeer de pagina opnieuw te laden.";
    });
})();
