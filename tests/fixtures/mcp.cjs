const readline = require('node:readline');

const lines = readline.createInterface({ input: process.stdin });
const tool = (name) => ({ name, inputSchema: { type: 'object' } });
const reply = (id, result) => console.log(JSON.stringify({ jsonrpc: '2.0', id, result }));

lines.on('line', (line) => {
  const request = JSON.parse(line);
  switch (request.method) {
    case 'initialize':
      reply(request.id, {
        protocolVersion: '2025-06-18',
        capabilities: { tools: {} },
        serverInfo: { name: 'fixture', version: '1.0' },
      });
      break;
    case 'tools/list':
      reply(request.id, request.params.cursor === 'next'
        ? { tools: [tool('version')] }
        : { tools: [tool('echo')], nextCursor: 'next' });
      break;
    case 'tools/call': {
      const args = request.params.arguments;
      const isError = !!args.error;
      const text = isError ? 'fixture rejected' : args.text;
      reply(request.id, { isError, content: [{ type: 'text', text }] });
      break;
    }
  }
});
