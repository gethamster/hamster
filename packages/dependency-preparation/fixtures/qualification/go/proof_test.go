package proof
import("testing"; "github.com/google/uuid")
func TestUUID(t *testing.T) { if uuid.MustParse("6ba7b810-9dad-11d1-80b4-00c04fd430c8").String() != "6ba7b810-9dad-11d1-80b4-00c04fd430c8" {t.Fatal("roundtrip")} }
