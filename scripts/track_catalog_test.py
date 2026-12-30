"""Pure identity and fail-closed checks for release catalogue locations."""
import unittest
from track_catalog import is_standalone_target, load, resolve, template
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

    def test_s3_keeps_the_storage_provider_and_private_bucket_out_of_source(self):
        value = {'uri': 's3://actual-artifacts/releases/build/manifest.json'}
        source = template(value, ENV)
        self.assertEqual(source['uri'], 's3://${SYSTEM_ARTIFACT_BUCKET}/releases/build/manifest.json')
        self.assertEqual(resolve(source, ENV), value)

    def test_enrolled_target_round_trips_without_renaming_future_target(self):
        enrolled = ENV['SYSTEM_INSTANCE_ID'] + '-linux-x86_64'
        artifact = {'uri': 'gs://actual-artifacts/releases/actual-instance-v1/app.tar',
                    'sha256': 'a' * 64, 'bytes': 123}
        value = {'components': {'agent': {'artifacts': {enrolled: artifact}}},
                 'targets': {enrolled: {'components': ['agent'], 'manifest': artifact},
                             'standalone-linux-x86_64': {'components': ['agent'], 'manifest': artifact}}}
        source = template(value, ENV)
        self.assertIn('${SYSTEM_INSTANCE_ID}-linux-x86_64', source['targets'])
        self.assertIn('standalone-linux-x86_64', source['targets'])
        self.assertEqual(resolve(source, ENV), value)

    def test_source_resolution_preserves_an_existing_enrolled_fixture_exactly(self):
        source = {'schema_version': 1, 'tracks': {'general-release': {
            'generation': 5, 'release_id': '${SYSTEM_INSTANCE_ID}-v1.2.3',
            'targets': {'${SYSTEM_INSTANCE_ID}-linux-x86_64': {'manifest': {
                'uri': 'gs://${SYSTEM_ARTIFACT_BUCKET}/releases/${SYSTEM_INSTANCE_ID}-v1.2.3/manifest.json',
                'sha256': 'c' * 64, 'bytes': 321}}}}}}
        live = {'schema_version': 1, 'tracks': {'general-release': {
            'generation': 5, 'release_id': 'actual-instance-v1.2.3',
            'targets': {'actual-instance-linux-x86_64': {'manifest': {
                'uri': 'gs://actual-artifacts/releases/actual-instance-v1.2.3/manifest.json',
                'sha256': 'c' * 64, 'bytes': 321}}}}}}
        self.assertEqual(resolve(source, ENV), live)
        self.assertEqual(template(live, ENV), source)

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

    def test_standalone_selector_accepts_only_enrolled_or_canonical_target(self):
        self.assertTrue(is_standalone_target('actual-instance-linux-x86_64', ENV))
        self.assertTrue(is_standalone_target('standalone-linux-x86_64', {}))
        self.assertFalse(is_standalone_target('other-linux-x86_64', ENV))
        self.assertFalse(is_standalone_target('actual-instance-linux-arm64', ENV))
        self.assertFalse(is_standalone_target('actual-instance-linux-x86_64', {}))

    def test_key_collisions_fail(self):
        with self.assertRaises(ValueError):
            resolve({'${SYSTEM_INSTANCE_ID}': 1, 'actual-instance': 2}, ENV)

    def test_example_catalog_resolves_without_changing_pins(self):
        import json
        path = Path(__file__).resolve().parents[1] / 'distribution/tracks.example.json'
        portable = json.loads(path.read_bytes())
        resolved = load(path, ENV)
        self.assertNotIn('${', str(resolved))
        self.assertEqual(template(resolved, ENV), portable)
        for name, track in portable['tracks'].items():
            for component, entry in track['components'].items():
                for target, artifact in entry['artifacts'].items():
                    actual = resolved['tracks'][name]['components'][component]['artifacts'][resolve(target, ENV)]
                    self.assertEqual((actual['sha256'], actual['bytes']),
                                     (artifact['sha256'], artifact['bytes']))


if __name__ == '__main__':
    unittest.main()
