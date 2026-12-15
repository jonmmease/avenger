import {build} from 'esbuild';
import {readFileSync,writeFileSync} from 'node:fs';

const result = await build({
    entryPoints: ['index.js'], bundle: true, minify: true, write: false,
    format: 'iife', globalName: 'api', platform: 'browser', target: 'es2022',
    legalComments: 'none'
});
// Both QuickJS and the classic worker embed one expression. Capture the
// decoder here, before a guest has had a chance to replace its prototype.
const body = result.outputFiles[0].text;
writeFileSync('bridge.js', `((Base, decode, apply) => {
    function TextDecoder(...args) {
        const decoder = new Base(...args);
        return {decode: bytes => apply(decode, decoder, [bytes])};
    }
    ${body}
    return api.bind;
})(TextDecoder, TextDecoder.prototype.decode, Reflect.apply)`);
const licenses = ['@uwdata/flechette', '@uwdata/wk-geojson'].map(
    pkg => pkg + '\n\n' + readFileSync('node_modules/' + pkg + '/LICENSE','utf8').trim()
);
writeFileSync('LICENSES.txt', licenses.join('\n\n') + '\n');
