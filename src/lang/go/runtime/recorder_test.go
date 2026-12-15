package recorder

import (
	"os"
	"path/filepath"
	"sync"
	"testing"
)

func resetRecorderForTest() {
	__qs_rt_once = sync.Once{}
	__qs_rt_entries = nil
	__qs_rt_has_act = false
	__qs_rt_rec_path = ""
	for i := range __qs_rt_seen {
		__qs_rt_seen[i].Store(0)
	}
}

func TestRecordingAndActivation(t *testing.T) {
	resetRecorderForTest()
	t.Cleanup(resetRecorderForTest)
	path := filepath.Join(t.TempDir(), "sites")
	if err := os.WriteFile(path, nil, 0600); err != nil {
		t.Fatal(err)
	}
	t.Setenv("QS_RECORD_SITES", path)
	t.Setenv("QS_MUTANT", "bad;100:7;0x2a:0x3;42:9;4:2147483648")

	// Concurrent calls to the same slot record it once and return its selected variant.
	const workers = 32
	var wg sync.WaitGroup
	for i := 0; i < workers; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			if got := __qs_rt_active(42, 0); got != 3 {
				t.Errorf("active variant = %d, want 3", got)
			}
		}()
	}
	wg.Wait()
	if got := __qs_rt_active(100, 0); got != 7 {
		t.Errorf("second variant = %d, want 7", got)
	}
	if got := __qs_rt_active(4, 0); got != -1 {
		t.Errorf("invalid variant = %d, want -1", got)
	}
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if string(data) != "42\n" {
		t.Fatalf("recorded sites = %q, want one 42 line", data)
	}
}
