import {build} from 'esbuild';
import {readFileSync,writeFileSync} from 'node:fs';
import {createRequire} from 'node:module';

// Flechette imports GeoArrow converters alongside its other readers. Their
// top-level allocations are private to the converters, so unused imports can go.
const geojson = {
    name: 'wk-geojson',
    setup(build) {
        build.onResolve({filter: /^@uwdata\/wk-geojson$/}, ({path, importer}) => ({
            path: createRequire(importer).resolve(path),
            sideEffects: false
        }));
    }
};

const result = await build({
    entryPoints: ['index.js'], bundle: true, minify: true, write: false,
    format: 'iife', globalName: 'api', platform: 'browser', target: 'es2022',
    legalComments: 'none', plugins: [geojson], metafile: true
});
// LICENSES.txt covers the packages shipped in the bridge.
const [output] = Object.values(result.metafile.outputs);
if (Object.keys(output.inputs).some(path => path.includes('@uwdata/wk-geojson/'))) {
    throw new Error('Unexpected wk-geojson code in bridge.js');
}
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
const license = readFileSync('node_modules/@uwdata/flechette/LICENSE','utf8').trim();
writeFileSync('LICENSES.txt', '@uwdata/flechette\n\n' + license + '\n');
