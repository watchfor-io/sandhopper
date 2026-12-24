// "The user's work": an interpreter starts, says so, then calculates for about 100 ms.
require('fs').writeSync(1, 'ready\n')
let s = 0
for (let i = 0; i < 45_000_000; i++) s = (s + i * 7) % 1000003
require('fs').writeSync(1, 'worked ' + s + '\n')
