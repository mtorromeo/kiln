//! FGK, the adaptive Huffman coder of D. E. Knuth's "Dynamic Huffman
//! Coding": a port of the decoder in xdelta3 3.1.0's `xdelta3-fgk.h`
//! (Joshua P. MacDonald, GPL 2 or later), with array indices for pointers.
//!
//! The tree starts with every symbol at weight zero and grows as symbols
//! are coded. A symbol not seen yet is sent as the path to the zero-weight
//! node, then its index among the remaining zero-weight symbols. One tree
//! serves a kind of section through the whole patch.

use super::bits::Bits;
use crate::{Result, corrupt};

const ALPHABET_SIZE: usize = 256;
const TOTAL_NODES: usize = 2 * ALPHABET_SIZE - 1;
const TOTAL_BLOCKS: usize = 2 * TOTAL_NODES;
/// No node or block.
const NIL: u16 = u16::MAX;

#[derive(Clone, Copy)]
struct Node {
    weight: u32,
    parent: u16,
    left_child: u16,
    right_child: u16,
    /// Neighbours in the order of weights.
    left: u16,
    right: u16,
    my_block: u16,
}

/// The decoder's tree (`fgk_stream`). The first `ALPHABET_SIZE` nodes are
/// the symbols; the others are internal nodes, taken in order. While a
/// symbol has weight zero, its `left_child` and `right_child` link it in
/// the list of zero-weight symbols.
pub(crate) struct Fgk {
    nodes: [Node; TOTAL_NODES],
    /// A used block holds its leader node; a free one the next free block.
    blocks: [u16; TOTAL_BLOCKS],
    free_block: u16,
    free_node: u16,
    root: u16,
    decode_ptr: u16,
    remaining_zeros: u16,
    /// zero_freq_count = 2^zero_freq_exp + zero_freq_rem.
    zero_freq_count: usize,
    zero_freq_exp: usize,
    zero_freq_rem: usize,
    coded_bits: [bool; 32],
    coded_depth: usize,
}

impl Default for Fgk {
    /// `fgk_alloc` and `fgk_init`.
    fn default() -> Self {
        let blank = Node {
            weight: 0,
            parent: NIL,
            left_child: NIL,
            right_child: NIL,
            left: NIL,
            right: NIL,
            my_block: NIL,
        };
        let mut h = Self {
            nodes: [blank; TOTAL_NODES],
            blocks: [NIL; TOTAL_BLOCKS],
            free_block: 0,
            free_node: ALPHABET_SIZE as u16,
            root: 0,
            decode_ptr: 0,
            remaining_zeros: 0,
            zero_freq_count: ALPHABET_SIZE + 2,
            zero_freq_exp: 0,
            zero_freq_rem: 0,
            coded_bits: [false; 32],
            coded_depth: 0,
        };
        // After two calls zero_freq_count is ALPHABET_SIZE.
        h.factor_remaining();
        h.factor_remaining();
        for (i, b) in h.blocks.iter_mut().enumerate() {
            *b = if i + 1 < TOTAL_BLOCKS {
                (i + 1) as u16
            } else {
                NIL
            };
        }
        for (i, n) in h.nodes.iter_mut().enumerate().take(ALPHABET_SIZE) {
            n.right_child = if i + 1 < ALPHABET_SIZE {
                (i + 1) as u16
            } else {
                NIL
            };
            n.left_child = if i >= 1 { (i - 1) as u16 } else { NIL };
        }
        h
    }
}

impl Fgk {
    fn n(&mut self, i: u16) -> &mut Node {
        &mut self.nodes[usize::from(i)]
    }

    fn get(&self, i: u16) -> Node {
        self.nodes[usize::from(i)]
    }

    /// Decodes a section of `size` bytes from `input`, all of which it must
    /// use (`xd3_decode_fgk`). Bits left in the last byte are padding.
    pub(crate) fn decode(&mut self, input: &[u8], size: usize) -> Result<Vec<u8>> {
        let mut bits = Bits::new(input);
        let mut out = Vec::with_capacity(size);
        while out.len() < size {
            if self.decode_bit(bits.bit()?)? {
                out.push(self.decode_data()?);
            }
        }
        if bits.used != input.len() {
            return Err(corrupt("secondary decoder finished with unused input"));
        }
        Ok(out)
    }

    /// Updates the tree as the encoder did for a section it coded and then
    /// sent uncompressed.
    pub(crate) fn learn(&mut self, raw: &[u8]) {
        for &b in raw {
            self.update_tree(u16::from(b));
        }
        // The first symbol made a new root; decoding starts from there.
        self.decode_ptr = self.root;
    }

    /// Takes one bit; true once a symbol is complete (`fgk_decode_bit`).
    fn decode_bit(&mut self, b: bool) -> Result<bool> {
        let ptr = self.get(self.decode_ptr);
        if ptr.weight == 0 {
            let bits_req = self.zero_freq_exp + usize::from(self.zero_freq_rem != 0);
            *self
                .coded_bits
                .get_mut(self.coded_depth)
                .ok_or_else(|| corrupt("secondary decoder invalid code"))? = b;
            self.coded_depth += 1;
            return Ok(self.coded_depth >= bits_req);
        }
        let next = if b { ptr.right_child } else { ptr.left_child };
        if next == NIL {
            return Err(corrupt("secondary decoder invalid code"));
        }
        self.decode_ptr = next;
        let node = self.get(next);
        if node.left_child == NIL {
            return Ok(node.weight != 0 || self.zero_freq_count == 1);
        }
        Ok(false)
    }

    /// The symbol the bits taken so far code (`fgk_decode_data`).
    fn decode_data(&mut self) -> Result<u8> {
        let mut elt = self.decode_ptr;
        if self.get(elt).weight == 0 {
            let mut n = 0usize;
            let depth = self.coded_depth.max(1);
            for &b in &self.coded_bits[..depth] {
                n = n << 1 | usize::from(b);
            }
            elt = self.nth_zero(n);
        }
        if usize::from(elt) >= ALPHABET_SIZE {
            return Err(corrupt("secondary decoder invalid code"));
        }
        self.coded_depth = 0;
        self.update_tree(elt);
        self.decode_ptr = self.root;
        Ok(elt as u8)
    }

    fn nth_zero(&self, mut n: usize) -> u16 {
        let mut ret = self.remaining_zeros;
        while n != 0 && self.get(ret).right_child != NIL {
            ret = self.get(ret).right_child;
            n -= 1;
        }
        ret
    }

    /// Counts symbol `n` once more (`fgk_update_tree`).
    fn update_tree(&mut self, n: u16) {
        let mut incr = if self.get(n).weight == 0 {
            self.increase_zero_weight(n)
        } else {
            n
        };
        while incr != self.root {
            self.move_right(incr);
            self.promote(incr);
            self.n(incr).weight += 1;
            incr = self.get(incr).parent;
        }
        let root = self.root;
        self.n(root).weight += 1;
    }

    /// Swaps `fwd` with the leader of its block (`fgk_move_right`).
    fn move_right(&mut self, fwd: u16) {
        let back = self.blocks[usize::from(self.get(fwd).my_block)];
        let f = self.get(fwd);
        if fwd == back || f.parent == back || f.weight == 0 {
            return;
        }
        let back_right = self.get(back).right;
        self.n(back_right).left = fwd;
        if f.left != NIL {
            self.n(f.left).right = back;
        }
        let tmp = f.right;
        self.n(fwd).right = back_right;
        if tmp == back {
            self.n(back).right = fwd;
        } else {
            self.n(tmp).left = back;
            self.n(back).right = tmp;
        }
        let tmp = self.get(back).left;
        self.n(back).left = f.left;
        if tmp == fwd {
            self.n(fwd).left = back;
        } else {
            self.n(tmp).right = fwd;
            self.n(fwd).left = tmp;
        }
        let (fwd_parent, back_parent) = (f.parent, self.get(back).parent);
        let fwd_is_right = self.get(fwd_parent).right_child == fwd;
        let back_is_right = self.get(back_parent).right_child == back;
        self.n(fwd).parent = back_parent;
        self.n(back).parent = fwd_parent;
        if fwd_is_right {
            self.n(fwd_parent).right_child = back;
        } else {
            self.n(fwd_parent).left_child = back;
        }
        if back_is_right {
            self.n(back_parent).right_child = fwd;
        } else {
            self.n(back_parent).left_child = fwd;
        }
        let block = self.get(fwd).my_block;
        self.blocks[usize::from(block)] = fwd;
    }

    /// Moves `node`, the leader of its block, into the next block
    /// (`fgk_promote`).
    fn promote(&mut self, node: u16) {
        let nd = self.get(node);
        let (my_right, my_left, cur_block) = (nd.right, nd.left, nd.my_block);
        if nd.weight == 0 {
            return;
        }
        // Whether `node` is one lighter than its right neighbour, which is
        // not the root: then it joins the neighbour's block.
        let joins_right = |h: &Self| {
            my_right != NIL
                && my_right != h.root
                && nd.weight == h.get(my_right).weight.wrapping_sub(1)
        };
        if my_left == nd.right_child && nd.left_child != NIL && self.get(nd.left_child).weight == 0
        {
            if joins_right(self) {
                self.free_block(cur_block);
                let block = self.get(my_right).my_block;
                self.n(node).my_block = block;
                self.n(my_left).my_block = block;
            }
            return;
        }
        if my_left == self.remaining_zeros {
            return;
        }
        if self.get(my_left).my_block == cur_block {
            self.blocks[usize::from(cur_block)] = my_left;
        } else {
            self.free_block(cur_block);
        }
        self.n(node).my_block = if joins_right(self) {
            self.get(my_right).my_block
        } else {
            self.make_block(node)
        };
    }

    /// Takes symbol `n` out of the zero-weight list into the tree
    /// (`fgk_increase_zero_weight`).
    fn increase_zero_weight(&mut self, n: u16) -> u16 {
        let this = n;
        if self.zero_freq_count == 1 {
            self.n(this).right_child = NIL;
            let right = self.get(this).right;
            let block = if self.get(right).weight == 1 {
                self.get(right).my_block
            } else {
                self.make_block(this)
            };
            self.n(this).my_block = block;
            self.remaining_zeros = NIL;
            return this;
        }
        let zero = self.remaining_zeros;
        let new = self.free_node;
        self.free_node += 1;
        let z = self.get(zero);
        {
            let ni = self.n(new);
            ni.parent = z.parent;
            ni.right = z.right;
            ni.weight = 0;
            ni.right_child = this;
            ni.left = this;
        }
        if zero == self.root {
            self.root = new;
            let b = self.make_block(this);
            self.n(this).my_block = b;
            let b = self.make_block(new);
            self.n(new).my_block = b;
        } else {
            let right = self.get(new).right;
            self.n(right).left = new;
            if self.get(z.parent).right_child == zero {
                self.n(z.parent).right_child = new;
            } else {
                self.n(z.parent).left_child = new;
            }
            let block = if self.get(right).weight == 1 {
                self.get(right).my_block
            } else {
                self.make_block(new)
            };
            self.n(new).my_block = block;
            self.n(this).my_block = block;
        }
        self.eliminate_zero(this);
        let zeros = self.remaining_zeros;
        self.n(new).left_child = zeros;
        {
            let t = self.n(this);
            t.right = new;
            t.left = zeros;
            t.parent = new;
            t.left_child = NIL;
            t.right_child = NIL;
        }
        self.n(zeros).parent = new;
        self.n(zeros).right = this;
        this
    }

    /// Takes `node` out of the zero-weight list (`fgk_eliminate_zero`).
    fn eliminate_zero(&mut self, node: u16) {
        if self.zero_freq_count == 1 {
            return;
        }
        self.factor_remaining();
        let nd = self.get(node);
        if nd.left_child == NIL {
            let next = self.get(self.remaining_zeros).right_child;
            self.remaining_zeros = next;
            self.n(next).left_child = NIL;
        } else if nd.right_child == NIL {
            self.n(nd.left_child).right_child = NIL;
        } else {
            self.n(nd.right_child).left_child = nd.left_child;
            self.n(nd.left_child).right_child = nd.right_child;
        }
    }

    fn make_block(&mut self, lead: u16) -> u16 {
        let b = self.free_block;
        self.free_block = self.blocks[usize::from(b)];
        self.blocks[usize::from(b)] = lead;
        b
    }

    fn free_block(&mut self, b: u16) {
        self.blocks[usize::from(b)] = self.free_block;
        self.free_block = b;
    }

    /// One zero-weight symbol fewer (`fgk_factor_remaining`).
    fn factor_remaining(&mut self) {
        self.zero_freq_count -= 1;
        let mut i = self.zero_freq_count;
        self.zero_freq_exp = 0;
        while i > 1 {
            self.zero_freq_exp += 1;
            i >>= 1;
        }
        self.zero_freq_rem = self.zero_freq_count - (1 << self.zero_freq_exp);
    }
}
