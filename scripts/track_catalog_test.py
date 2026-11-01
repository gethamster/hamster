"""Pure identity and fail-closed checks for release catalogue locations."""
import unittest
from track_catalog import load, resolve, template
from pathlib import Path

ENV = {'SYSTEM_ARTIFACT_BUCKET': 'actual-artifacts', 'SYSTEM_PROJECT_ID': 'actual-project',
       'SYSTEM_INSTANCE_ID': 'actual-instance'}


class CatalogTests(unittest.TestCase):
    def test_round_trip_keeps_exact_artifact_identity(self):
        value = {'release_id': 'actual-instance-v1.2.3', 'artifact': {
            'uri': 'gs://actual-artifacts/releases/actual-instance-v1.2.3/app.tar',
            'sha256': 'a' * 64, 'bytes': 123}, 'image':
            'oci://us-central1-docker.pkg.dev/actual-project/apps/agent@sha256:' + 'b' * 64}
        portable = template(value, ENV)
        self.assertEqual(resolve(portable, ENV), value)
        self.assertEqual(portable['artifact']['sha256'], value['artifact']['sha256'])
        self.assertEqual(portable['artifact']['bytes'], 123)
        self.assertNotIn('actual-', str(portable))
        self.assertEqual(value['release_id'], 'actual-instance-v1.2.3')

    def test_only_enrolled_location_prefixes_are_templated(self):
        value = {'uri': 'gs://another-bucket/releases/other-v1/app.tar',
                 'note': 'actual-instance is outside the release prefix'}
        self.assertEqual(template(value, ENV), value)

    def test_unknown_missing_malformed_and_unsafe_bindings_fail(self):
        for text in ('${HOME}', '${SYSTEM_STATE_BUCKET}', '${SYSTEM_INSTANCE_ID',
                     '${SYSTEM_INSTANCE_ID}'):
            with self.assertRaises(ValueError):
                resolve({'x': text}, {})
        for name in ENV:
            with self.assertRaises(ValueError):
                resolve({'x': '${' + name + '}'}, {**ENV, name: '../escape'})

    def test_duplicate_json_fields_fail_before_resolution(self):
        import tempfile
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'tracks.json'
            path.write_text('{"schema_version":1,"schema_version":2}')
            with self.assertRaises(ValueError):
                load(path, ENV)

    def test_key_collisions_fail(self):
        with self.assertRaises(ValueError):
            resolve({'${SYSTEM_INSTANCE_ID}': 1, 'actual-instance': 2}, ENV)

    def test_checked_in_catalog_resolves_without_changing_pins(self):
        import json
        path = Path(__file__).resolve().parents[1] / 'distribution/tracks.json'
        portable = json.loads(path.read_bytes())
        resolved = load(path, ENV)
        self.assertNotIn('${', str(resolved))
        self.assertEqual(template(resolved, ENV), portable)
        for name, track in portable['tracks'].items():
            for component, entry in track['components'].items():
                for target, artifact in entry['artifacts'].items():
                    actual = resolved['tracks'][name]['components'][component]['artifacts'][target]
                    self.assertEqual((actual['sha256'], actual['bytes']),
                                     (artifact['sha256'], artifact['bytes']))


if __name__ == '__main__':
    unittest.main()
