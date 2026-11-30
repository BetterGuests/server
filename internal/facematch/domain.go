package facematch

type tensor struct {
	shape []int
	data  []float32
}

type attribute struct {
	number  float32
	integer int64
	text    string
	list    []int64
}

type node struct {
	operator   string
	inputs     []string
	outputs    []string
	attributes map[string]attribute
}

type graph struct {
	nodes    []node
	weights  map[string]*tensor
	integers map[string][]int
	outputs  []string
}

type picture struct {
	width  int
	height int
	pixels []uint8
}

type point struct {
	x float64
	y float64
}

type detection struct {
	left      float64
	top       float64
	width     float64
	height    float64
	landmarks [landmarkCount]point
	score     float64
}

type Matcher struct {
	detector   *graph
	recognizer *graph
	busy       chan struct{}
}
