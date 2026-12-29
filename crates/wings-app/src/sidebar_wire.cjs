// Small JSON-RPC peer for the sidebar transport tests. Only short text frames are needed.
const http = require('node:http')
const { createHash } = require('node:crypto')
const replies = JSON.parse(process.argv[2])
const server = http.createServer((req, res) => {
  const chunks = []
  req.on('data', part => chunks.push(part))
  req.on('end', () => {
    const method = `${req.method} ${req.url}`
    const params = chunks.length ? JSON.parse(Buffer.concat(chunks)) : {}
    console.log(JSON.stringify({method, params}))
    if (method.startsWith('POST /api/profiles/ops/export') && !replies[method]) {
      // Package exactly the received overlay alongside a synthetic agent file.
      const fs = require('node:fs')
      const root = fs.mkdtempSync(require('node:path').join(require('node:os').tmpdir(), 'bundle-'))
      let bytes
      try {
        fs.mkdirSync(`${root}/ops`)
        fs.writeFileSync(`${root}/ops/SOUL.md`, 'A synthetic agent')
        fs.writeFileSync(`${root}/ops/desktop.json`, params.extra_files?.['desktop.json'] ?? '')
        bytes = require('node:child_process').execFileSync('tar', ['-czf', '-', '-C', root, 'ops'])
      } finally {
        fs.rmSync(root, {recursive: true, force: true})
      }
      if (method.endsWith('/download')) {
        res.writeHead(200, {'content-type': 'application/gzip'})
        return res.end(bytes)
      }
      require('node:fs').writeFileSync(params.output, bytes)
      return res.end(JSON.stringify({archive:params.output, ok:true}))
    }
    res.writeHead(200, {'content-type': 'application/json'})
    res.end(JSON.stringify(replies[method] ?? {}))
  })
})
server.on('upgrade', (req, socket) => {
  const accept = createHash('sha1').update(req.headers['sec-websocket-key'] + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest('base64')
  socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`)
  socket.on('error', () => socket.destroy())
  function send(frame) {
    const body = Buffer.from(JSON.stringify({jsonrpc:'2.0', ...frame}))
    const n = body.length
    socket.write(Buffer.concat([Buffer.from(n < 126 ? [129, n] : [129, 126, n >> 8, n & 255]), body]))
  }
  send({method:'event', params:{type:'gateway.ready', payload:{session_authority:true}}})
  let data = Buffer.alloc(0)
  socket.on('data', chunk => {
    data = Buffer.concat([data, chunk])
    while (data.length >= 6) {
      if (data[0] !== 129) return socket.end()
      const i = (data[1] & 127) === 126 ? 4 : 2
      const n = i === 4 ? data.readUInt16BE(2) : (data[1] & 127)
      if (data.length < i + 4 + n) return
      const body = data.subarray(i + 4, i + 4 + n)
      for (let j = 0; j < n; j++) body[j] ^= data[i + j % 4]
      data = data.subarray(i + 4 + n)
      const {method, id, params} = JSON.parse(body)
      console.log(JSON.stringify({method, params}))
      if (id === undefined) continue
      const result = replies[method]
      if (result === null) send({id, error:{code:-32601, message:'Method not found'}})
      else send({id, result:result ?? {}})
    }
  })
})
server.listen(0, '127.0.0.1', () => console.log(`http://127.0.0.1:${server.address().port}`))
process.stdin.resume().on('end', () => process.exit())
