// A headless Node-RED for editor.test.mjs: the runtime and editor API embedded in an HTTP server on a free port,
// loading this package as an installed module (nodesDir). Prints "listening on PORT" once it has started.
// Usage: node editor-server.js <userDir>
const http = require('node:http')
const path = require('node:path')
const RED = require('node-red')

// RED.httpAdmin (an express app, so a request handler) only exists once RED.init has run
const server = http.createServer((req, res) => RED.httpAdmin(req, res))
RED.init(server, {
  userDir: process.argv[2],
  nodesDir: [path.join(__dirname, '..')],
  httpAdminRoot: '/',
  httpNodeRoot: '/api',
  uiPort: 0,
  flowFile: 'flows.json',
  logging: { console: { level: 'warn' } },
  editorTheme: { tours: false },
})
server.listen(0, '127.0.0.1', () => {
  RED.start().then(() => console.log(`listening on ${server.address().port}`))
})
