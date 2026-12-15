// Loading indicator while the official news index waits for first paint.
(() => {
  if (window !== top || location.origin !== "https://news.web.nhk" || !/^\/newsweb\/?$/.test(location.pathname)) return
  const ready = () => document.querySelector("body a[href*='/newsweb/na/'],dialog[open],body form") ||
    document.readyState === "complete" || (document.body?.innerText.trim().length || 0) > 40
  let host, done = false
  const close = () => { done = true; host?.remove(); clearInterval(watch) }
  const watch = setInterval(() => {
    if (ready()) { close(); return }
    if (host || !document.body) return
    host = document.createElement("aside")
    host.id = "lp-news"
    host.style.cssText = "all:initial;position:fixed;inset:0;z-index:99999;display:block;overflow:auto;background:#f5f6fa"
    const shadow = host.attachShadow({mode:"open"})
    const add = (parent,tag,content,css) => {
      const v = document.createElement(tag)
      v.textContent = content
      v.style.cssText = css
      parent.append(v)
      return v
    }
    const box = add(shadow,"div","","font:16px/1.5 system-ui,'Yu Gothic UI',sans-serif;color:#11274a")
    const mast = add(box,"header","","background:#153472;color:white;padding:22px 19px 18px;border-top:6px solid #d53352")
    add(mast,"button","查看官网","float:right;background:transparent;border:1px solid #bcd1ed;color:white;padding:7px 12px;border-radius:18px;cursor:pointer").onclick = close
    add(mast,"b","NHK   ニュース","font-size:23px;font-weight:800;letter-spacing:0.5px")
    const status = add(box,"div","正在加载 NHK 日语新闻…","padding:20px 18px;font-size:15px;color:#475c79")
    add(box,"button","重新加载","margin:20px 16px;padding:8px 19px;border:0;border-radius:16px;background:#e2e9f5;color:#132f63;cursor:pointer").onclick = () => location.reload()
    document.documentElement.append(host)
    // Show the original site as soon as it has content, including NHK ONE prompts.
    setTimeout(() => {
      if (!done) status.textContent = "官网响应较慢，仍在加载。可等待或重试。"
    },12000)
  },350)
  window.addEventListener("pagehide",close,{once:true})
})()
