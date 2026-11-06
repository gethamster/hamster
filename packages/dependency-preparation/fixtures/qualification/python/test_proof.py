import simplejson
from simplejson import _speedups
assert simplejson.loads(simplejson.dumps({'number': 123})) == {'number': 123}
print('Native extension:', _speedups.__file__)
